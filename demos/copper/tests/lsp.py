#!/usr/bin/env python3
"""Exercise Copper Lava's LSP client through the real editor. See LSP.md."""

import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import pty
import signal
import subprocess
import sys
import tempfile
import termios
import time
import unittest

from accept import ROOT, Session, environment


SOURCE = """pub fn copper_answer(x:i32)->i32{x + 1i32}
pub fn main() -> i32 {
    copper_answer(41i32)
}
"""
FORMATTED = """pub fn copper_answer(x: i32) -> i32 {
    x + 1i32
}

pub fn main() -> i32 {
    copper_answer(41i32)
}
"""
CALL = 'jj0llllll'
HOVER = ':LspHover<Return>'
FORMAT = ':LspFormat<Return>'
START = ':LspStart<Return>'
STOP = ':LspStop<Return>'
CLOSE = '<Escape>'
TD = 'textDocument/'


def span(line, start, end):
    return {'start': {'line': line, 'character': start}, 'end': {'line': line, 'character': end}}


def incoming():
    stream = sys.stdin.buffer
    while header := stream.readline(8192):
        headers = {}
        while header != b'\r\n':
            key, value = header.decode('ascii').rstrip('\r\n').split(':', 1)
            headers[key.lower()] = value.strip()
            header = stream.readline(8192)
        size = int(headers['content-length'])
        if not 0 < size <= 16 * 1024 * 1024:
            raise ValueError(f'invalid length {size}')
        message = json.loads(stream.read(size).decode('utf-8'))
        if message['jsonrpc'] != '2.0':
            raise ValueError('expected JSON-RPC 2.0')
        yield message


def send(**fields):
    body = json.dumps(dict(jsonrpc='2.0', **fields), ensure_ascii=False).encode()
    header = f'Content-Length: {len(body)}\r\n\r\n'.encode()
    for chunk in (header[:7], header[7:] + body[:3], body[3:]):
        sys.stdout.buffer.write(chunk)
        sys.stdout.buffer.flush()


def serve(log, mode):
    """A real stdio peer. The test process independently checks the wire log."""
    count = 0
    for message in incoming():
        print(json.dumps([os.getpid(), message]), file=log, flush=True)
        method = message.get('method')
        params = message.get('params')
        if method == 'exit':
            return
        if method == TD + 'didOpen' and mode == 'push':
            document = params['textDocument']
            diag = dict(range=span(0, 0, 1), message='current warning', severity=2)
            send(method=TD + 'publishDiagnostics', params=dict(
                uri=document['uri'], version=document['version'], diagnostics=[diag]))
            send(method=TD + 'publishDiagnostics', params=dict(
                uri=document['uri'], version=document['version'] - 1,
                diagnostics=[dict(diag, message='obsolete warning')]))
            send(method='workspace/configuration', id='get-settings',
                 params=dict(items=[{'section': 'flurry'}]))
        if not method or 'id' not in message:
            continue
        seq = message['id']
        if method == 'initialize':
            sync = dict(openClose=True, change=2, save=True) if mode == 'incremental' else 1
            caps = dict(textDocumentSync=sync, hoverProvider=True, definitionProvider=True,
                        documentFormattingProvider=True, positionEncoding='utf-16')
            if mode == 'unsupported':
                caps['positionEncoding'] = 'utf-8'
            send(id=seq, result=dict(capabilities=caps))
        elif method == 'shutdown':
            send(id=seq, result=None)
        elif method == TD + 'hover':
            count += 1
            if mode == 'truncated':
                sys.stdout.buffer.write(b'Content-Length: 100\r\n\r\n{"partial":')
                sys.stdout.buffer.flush()
                return
            if mode == 'stall':
                time.sleep(60)
                return
            if mode == 'delayed':
                while not Path('release').exists():
                    time.sleep(0.01)
            if mode == 'error' and count == 1:
                send(id=seq, error=dict(code=-32603, message='controlled failure'))
                continue
            if mode == 'push':
                send(id=seq + 9999, result=dict(contents='wrong response'))
            send(id=seq, result=dict(contents=dict(kind='plaintext', value=f'铜 hover {count}')))
        elif method == TD + 'definition':
            target = Path.cwd() / 'lib 铜#.fl'
            send(id=seq, result=[dict(uri=target.as_uri(), range=span(1, 3, 6))])
        elif method == TD + 'formatting':
            # Both ranges address the original document, in UTF-16 code units.
            edits = [dict(range=span(0, 0, 1), newText='first'),
                     dict(range=span(0, 3, 4), newText='last')]
            if mode == 'overlap':
                edits.append(dict(range=span(0, 0, 3), newText='overlap'))
            send(id=seq, result=edits)
        else:
            send(id=seq, error=dict(code=-32601, message=f'unknown method {method}'))


class Client(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix='lava-lsp-')
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        self.cwd = self.home / 'workspace'
        self.cwd.mkdir()
        self.file = self.cwd / 'main.fl'
        self.file.write_text(SOURCE, encoding='utf-8')
        self.log = self.home / 'requests.jsonl'

    def env(self, mode):
        env = environment(self.home)
        if mode is None:
            env.update(LAVA_STAGE1=str(FLAGS.stage1), LAVA_SYSROOT=str(FLAGS.sysroot))
        else:
            launcher = self.home / 'mock'
            if mode != 'missing':
                launcher.write_text(
                    f'#!{sys.executable} -B\nimport sys\n'
                    f'sys.path.insert(0, {str(Path(__file__).resolve().parent)!r})\n'
                    'from lsp import serve\n'
                    f'with open({str(self.log)!r}, "a") as log: serve(log, {mode!r})\n')
                launcher.chmod(0o700)
            env.update(LAVA_LSP_SERVER=str(launcher))
        return env

    @contextmanager
    def running(self, mode, *args, tty=None):
        cmd = [FLAGS.bin, '--workspace', self.cwd, '-q', *args, self.file]
        with subprocess.Popen(cmd, cwd=self.cwd, env=self.env(mode), start_new_session=True,
                              stdin=subprocess.DEVNULL if tty is None else tty,
                              stdout=subprocess.PIPE if tty is None else tty,
                              stderr=subprocess.PIPE if tty is None else tty) as proc:
            try:
                yield proc
            finally:
                # Also stop an orphaned server if the editor crashed or timed out.
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                else:
                    if proc.returncode is not None:
                        self.fail('language server survived editor shutdown')

    def editor(self, keys, mode=None, timeout=45):
        dump = self.home / 'frame'
        dump.unlink(missing_ok=True)
        with self.running(mode, '--cols', '120', '--rows', '32', '--dump-frame', dump,
                          '--headless', '--keys', keys) as proc:
            out, err = proc.communicate(timeout=timeout)
            self.assertEqual(proc.returncode, 0, (err[-1000:], out[-500:]))
        frame = dump.read_text()
        self.assertEqual(len(frame.splitlines()), 32, frame)
        return frame

    def requests(self):
        return [json.loads(line) for line in self.log.read_text().splitlines()]


class Real(Client):
    def test_hover(self):
        frame = self.editor(CALL + HOVER)
        self.assertIn('Verified', frame)
        self.assertIn('P4', frame)

    def test_definition(self):
        frame = self.editor(CALL + ':LspDefinition<Return>')
        self.assertIn('Ln 1, Col 8', frame)

    def test_references(self):
        keys = CALL + ':LspReferences<Return>'
        frame = self.editor(keys)
        self.assertIn('main.fl:1:8', frame)
        self.assertIn('main.fl:3:5', frame)

    def test_diagnostics(self):
        self.file.write_text(SOURCE.replace('x + 1i32', 'x+1i32'))
        frame = self.editor(':LspDiagnostics<Return>')
        self.assertIn('binary operator needs whitespace', frame)

    def test_format(self):
        frame = self.editor(FORMAT)
        self.assertIn('copper_answer(x: i32) -> i32 {', frame)
        self.assertEqual(self.file.read_text(), SOURCE)
        self.editor(FORMAT + ':w<Return>')
        self.assertEqual(self.file.read_bytes(), FORMATTED.encode())

    def test_completion(self):
        self.file.write_text(SOURCE.replace('copper_answer(41i32)', 'co(41i32)'))
        self.editor(CALL + ':LspComplete<Return>copper_answer<Return>:w<Return>')
        self.assertEqual(self.file.read_text(), SOURCE)

    def test_symbols(self):
        frame = self.editor(':LspSymbols<Return>j<Return>')
        self.assertIn('Ln 2, Col 8', frame)

    def test_unsaved_changes(self):
        # Introduce an error in memory only, then ask the same server to recheck.
        keys = START + '0' + 'l' * SOURCE.index(' +') + 'x:LspDiagnostics<Return>'
        frame = self.editor(keys)
        self.assertIn('binary operator needs whitespace', frame)
        self.assertEqual(self.file.read_text(), SOURCE)

    def test_many_requests(self):
        # Each call targets the preceding declaration. Any missed response
        # leaves the caret short of line 1, even when the final one succeeds.
        source = 'pub fn item0000() -> i32 { 1i32 }\n' + ''.join(
            f'pub fn item{i:04}() -> i32 {{ item{i-1:04}() }}\n' for i in range(1, FLAGS.stress + 1))
        self.file.write_text(source)
        keys = 'G' + '0f{lll:LspDefinition<Return>' * FLAGS.stress
        started = time.monotonic()
        frame = self.editor(keys, timeout=120)
        self.assertIn('Ln 1, Col 8', frame)
        self.assertEqual(self.file.read_text(), source)
        print(f'Stage-1: {FLAGS.stress} chained jumps, '
              f'{time.monotonic() - started:.3f}s including editor/server startup')


class Peer(Client):
    def test_input_during_request(self):
        master, slave = pty.openpty()
        self.addCleanup(os.close, master)
        self.addCleanup(os.close, slave)
        termios.tcsetwinsize(slave, (32, 120))
        saved = termios.tcgetattr(slave)
        with self.running('delayed', tty=slave) as proc:
            screen = Session(master, slave, proc, saved)
            screen.until(b'Ln 1, Col 1')
            screen.send(b':LspHover\r')
            until = time.monotonic() + 5
            while not self.log.exists() or TD + 'hover' not in self.log.read_text():
                if time.monotonic() >= until:
                    self.fail('hover was not submitted')
                time.sleep(0.01)
            screen.send(b'j')
            screen.until(b'Ln 2, Col 1', timeout=3)
            screen.send(b':LspInfo\r')
            screen.until(b'LSP busy', timeout=3)
            (self.cwd / 'release').touch()
            screen.send(b':LspStop\r')
            screen.until(b'LSP stopped')
            screen.send(b':q!\r')
            self.assertEqual(screen.restored(), 0)
            self.assertEqual(termios.tcgetattr(slave), saved)

    def test_live_document_sync_without_a_query(self):
        master, slave = pty.openpty()
        self.addCleanup(os.close, master)
        self.addCleanup(os.close, slave)
        termios.tcsetwinsize(slave, (32, 120))
        saved = termios.tcgetattr(slave)
        with self.running('ok', tty=slave) as proc:
            screen = Session(master, slave, proc, saved)
            screen.until(b'Ln 1, Col 1')
            screen.send(b':LspStart\r')
            screen.until(b'LSP ready')
            screen.send('i改'.encode())
            until = time.monotonic() + 4
            while TD + 'didChange' not in self.log.read_text():
                if time.monotonic() >= until:
                    self.fail('no didChange after idle time')
                time.sleep(0.02)
            # A contiguous ESC + ":" denotes Meta-: in a terminal.
            screen.until(b'INSERT')
            screen.send(b'\x1b')
            screen.until(b'NORMAL')
            screen.send(b':q!\r')
            self.assertEqual(screen.restored(), 0)
        changes = [r['params'] for _, r in self.requests() if r['method'] == TD + 'didChange']
        self.assertEqual(changes[-1]['contentChanges'], [dict(text='改' + SOURCE)])
        self.assertEqual(self.file.read_text(), SOURCE)

    def test_cached_diagnostics_and_explicit_close(self):
        report = ':LspDiagnostics<Return>'
        frame = self.editor(START + report + ':bd<Return>' + report, 'push')
        self.assertIn('current warning', frame)
        self.assertNotIn('obsolete warning', frame)
        self.assertNotIn(TD + 'diagnostic', [r.get('method') for _, r in self.requests()])
        self.log.unlink()
        self.editor(START + ':bd<Return>' + STOP, 'ok')
        methods = [r['method'] for _, r in self.requests()]
        self.assertEqual(methods.count(TD + 'didClose'), 1)
        self.assertLess(methods.index(TD + 'didClose'), methods.index('shutdown'))

    def test_lifecycle(self):
        keys = START + HOVER + CLOSE + ':LspRestart<Return>' + HOVER + CLOSE + STOP
        self.assertIn('LSP stopped', self.editor(keys + ':LspInfo<Return>', 'ok'))
        sessions = {}
        for pid, request in self.requests():
            sessions.setdefault(pid, []).append(request)
        self.assertEqual(len(sessions), 2)
        for session in sessions.values():
            self.assertEqual([r['method'] for r in session], [
                'initialize', 'initialized', TD + 'didOpen', TD + 'hover',
                TD + 'didClose', 'shutdown', 'exit'])
            self.assertEqual(session[0]['params']['rootUri'], self.cwd.as_uri())
            self.assertEqual(session[2]['params']['textDocument']['text'], SOURCE)
            self.assertEqual(session[4]['params']['textDocument']['uri'], self.file.as_uri())

    def test_uri_position_and_unsaved_sync(self):
        self.file = self.cwd / '铜 #1%.fl'
        text = '铜🙂a"\\\\b\n'
        self.file.write_text(text)
        frame = self.editor(START + 'll' + HOVER + CLOSE + 'x' + HOVER, 'ok')
        self.assertIn('铜 hover 2', frame)
        requests = [r for _, r in self.requests()]
        opened, = [r['params']['textDocument'] for r in requests if r['method'] == TD + 'didOpen']
        self.assertEqual(opened, dict(uri=self.file.as_uri(), version=1, text=text, languageId='flurry'))
        hover = [r['params'] for r in requests if r['method'] == TD + 'hover']
        self.assertEqual(hover[0]['position'], dict(line=0, character=3))
        self.assertEqual(hover[0]['textDocument']['uri'], self.file.as_uri())
        change, = [r['params'] for r in requests if r['method'] == TD + 'didChange']
        self.assertEqual(change['textDocument'], dict(version=2, uri=self.file.as_uri()))
        self.assertEqual(change['contentChanges'], [dict(text=text.replace('a', ''))])
        self.assertEqual(self.file.read_text(), text)

    def test_many_edits(self):
        step = 'iZ<Escape>' + HOVER + CLOSE + 'x' + HOVER + CLOSE
        keys = step * (FLAGS.stress // 2) + ('iZ<Escape>' + HOVER + CLOSE) * (FLAGS.stress % 2)
        self.editor(START + keys + STOP, 'ok', timeout=120)
        log = self.requests()
        self.assertEqual(len({pid for pid, _ in log}), 1)
        ids = [r['id'] for _, r in log if 'id' in r]
        self.assertEqual(len(set(ids)), len(ids))
        edits = [r for _, r in log if r['method'] in (TD + 'didChange', TD + 'hover')]
        self.assertEqual(len(edits), FLAGS.stress * 2)
        for i in range(FLAGS.stress):
            change, hover = edits[i*2:i*2+2]
            self.assertEqual(hover['method'], TD + 'hover')
            self.assertEqual(change['params']['textDocument']['version'], i + 2)
            text = SOURCE if i % 2 else 'Z' + SOURCE
            self.assertEqual(change['params']['contentChanges'], [dict(text=text)])

    def test_incremental_and_save(self):
        self.file.write_text('a\nx🙂\n')
        self.editor(START + 'iY<Escape>' + HOVER + CLOSE + ':w<Return>' + STOP, 'incremental')
        events = [r for _, r in self.requests() if r['method'].startswith(TD)]
        self.assertEqual([r['method'] for r in events], [
            TD + name for name in ('didOpen', 'didChange', 'hover', 'didSave', 'didClose')])
        self.assertEqual(events[1]['params']['contentChanges'], [
            dict(text='Ya\nx🙂\n', range=dict(start=dict(line=0, character=0),
                                            end=dict(line=2, character=0)))])
        self.assertEqual(self.file.read_text(), 'Ya\nx🙂\n')

    def test_cross_file_definition(self):
        (self.cwd / 'lib 铜#.fl').write_text('header\n铜🙂abc\n')
        frame = self.editor(':LspDefinition<Return>', 'ok')
        self.assertIn('lib 铜#.fl', frame)
        # One CJK glyph and one emoji take four display cells, three UTF-16 units.
        self.assertIn('Ln 2, Col 5', frame)

    def test_multiple_edits_and_undo(self):
        self.file.write_text('A🙂B\n')
        self.editor(FORMAT + 'u:w<Return>', 'ok')
        self.assertEqual(self.file.read_text(), 'A🙂B\n')
        self.editor(FORMAT + ':w<Return>', 'ok')
        self.assertEqual(self.file.read_text(), 'first🙂last\n')

    def test_overlap_rejects_entire_edit(self):
        self.file.write_text('A🙂B\n')
        frame = self.editor(FORMAT, 'overlap')
        self.assertIn('overlapping edits', frame)
        self.assertIn('A🙂B', frame)
        self.assertNotIn('first', frame)

    def test_push_and_interleaved_messages(self):
        frame = self.editor(HOVER, 'push')
        self.assertIn('铜 hover 1', frame)
        reply, = [r for _, r in self.requests() if r.get('id') == 'get-settings']
        self.assertEqual(reply['result'], [None])
        frame = self.editor(HOVER + CLOSE + ':LspDiagnostics<Return>', 'push')
        self.assertIn('current warning', frame)
        self.assertNotIn('obsolete warning', frame)

    def test_server_error(self):
        self.assertIn('controlled failure', self.editor(HOVER, 'error'))
        self.assertIn('铜 hover 2', self.editor(HOVER + HOVER, 'error'))

    def test_incomplete_response(self):
        self.assertIn('partial frame', self.editor(HOVER, 'truncated'))

    def test_missing_server(self):
        self.assertIn('Cannot start language server', self.editor(START, 'missing'))

    def test_unsupported_position_encoding(self):
        self.assertIn('did not negotiate UTF-16', self.editor(START, 'unsupported'))

    def test_timeout(self):
        frame = self.editor(HOVER, 'stall', timeout=25)
        self.assertIn('timed out', frame)
        self.assertEqual(self.file.read_text(), SOURCE)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bin', type=Path, default=ROOT / 'target/copper/lava')
    parser.add_argument('--stage1', type=Path, default=os.environ.get('LAVA_STAGE1'))
    parser.add_argument('--sysroot', type=Path, default=ROOT / 'library')
    parser.add_argument('--stress', type=int, default=100, help='requests in each stress case')
    parser.add_argument('tests', nargs='*', help='optional selector, e.g. Peer or Real.test_hover')
    FLAGS = parser.parse_args()
    if not 1 <= FLAGS.stress <= 2000:
        parser.error('--stress must be between 1 and 2000')
    FLAGS.bin = FLAGS.bin.resolve(strict=True)
    if not FLAGS.tests or any(t.split('.')[0] == 'Real' for t in FLAGS.tests):
        if not FLAGS.stage1:
            matches = list(ROOT.glob('target/bootstrap-*/stage1'))
            if len(matches) != 1:
                parser.error('select a Stage-1 executable with --stage1')
            FLAGS.stage1 = matches[0]
        FLAGS.stage1 = FLAGS.stage1.resolve(strict=True)
        FLAGS.sysroot = FLAGS.sysroot.resolve(strict=True)
        print(f'Lava {FLAGS.bin}, Stage-1 {FLAGS.stage1}, sysroot {FLAGS.sysroot}', flush=True)
    unittest.main(argv=[sys.argv[0], *FLAGS.tests], verbosity=2)

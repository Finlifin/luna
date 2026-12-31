#!/usr/bin/env python3
"""Run Copper/Lava as a user would, on Linux x86-64 with Python 3.11+.

From the Luna root:
    python3 -B demos/copper/tests/accept.py --bin target/copper/lava
    python3 -B demos/copper/tests/accept.py --reference ~/app/lava/target/release/lava

The second command additionally replays editing scenarios in the original
Lava on independent copies. Use --reference-only to check the oracle alone.
All file writes, shell cwd, histories and VM caches belong to temporary dirs.
"""

import argparse
import codecs
from contextlib import contextmanager
import os
from pathlib import Path
import pty
import re
import select
import signal
import subprocess
import sys
import tempfile
import termios
import time
import unicodedata
import unittest


ROOT = Path(__file__).resolve().parents[3]
COPPER = ROOT / 'target/copper/lava'
REFERENCE = None
REFERENCE_ONLY = False
CSI = re.compile(r'\x1b\[[0-?]*[ -/]*[@-~]')


def environment(home):
    return {
        'PATH': '/usr/bin:/bin', 'TERM': 'xterm-256color', 'LANG': 'C.UTF-8',
        'SHELL': '/bin/sh', 'HOME': str(home), 'TMPDIR': str(home),
        'XDG_CACHE_HOME': str(home / '.cache'), 'XDG_CONFIG_HOME': str(home / '.config'),
        'XDG_STATE_HOME': str(home / '.state'), 'LAVA_WINDOW_STATE_FILE': str(home / 'window'),
        'LAVA_NSBC_CACHE_DIR': str(home / 'nsbc'),
    }


def headless(cwd, keys, *paths, cols=100, rows=30, reference=False):
    # The original --workspace points at its Nessa extension graph. Copper's
    # --workspace is the editable directory. Pass absolute fixture paths to both.
    if reference:
        cmd = [REFERENCE, '--workspace', REFERENCE.parents[2]]
    else:
        dump = cwd / 'screen.txt'
        dump.unlink(missing_ok=True)
        cmd = [COPPER, '--workspace', cwd, '--cols', str(cols), '--rows', str(rows),
               '--dump-frame', dump]
    cmd.extend(['-q', '--headless', '--keys', keys, *paths])
    p = subprocess.run(cmd, cwd=cwd, env=environment(cwd.parent), capture_output=True,
                       stdin=subprocess.DEVNULL, timeout=120 if reference else 15)
    if p.returncode:
        raise AssertionError(f'{cmd} exited {p.returncode}: {p.stderr[-1500:]!r} {p.stdout[-300:]!r}')
    if reference:
        return
    frame = dump.read_text(encoding='utf-8')
    if '\033' in frame or len(frame.splitlines()) != rows:
        raise AssertionError(f'Expected {rows} plain-text rows, got {frame!r}')
    return frame


class Fixture(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        tmp = tempfile.TemporaryDirectory(prefix='copper-lava-')
        cls.addClassCleanup(tmp.cleanup)
        cls.base = Path(tmp.name).resolve()

    def setUp(self):
        self.cwd = self.base / self._testMethodName
        self.cwd.mkdir()

    def file(self, name, content):
        path = self.cwd / name
        path.write_bytes(content.encode())
        return path


class Replay(Fixture):
    def test_both_editors(self):
        # Explicit <Space> works in both key grammars. Compare exact disk
        # bytes independently, without normalizing newlines or UTF-8.
        scenarios = [
            ('insert', 'abc\n', 'iHello<Space>Lava<Return>X<Escape>', 'Hello Lava\nXabc\n'),
            ('unicode', 'abc', 'i铜λ<Escape>', '铜λabc\n'),
            ('motion', 'one\n铜λx\n', 'j0lx', 'one\n铜x\n'),
            ('undo', 'abc\n', 'iFoo<Escape>u<C-r>', 'Fooabc\n'),
            ('emacs', 'abc\n', '<C-z><C-e>X<C-z>', 'abcX\n'),
            ('crlf', 'one\r\ntwo\r\n', 'j0x', 'one\r\nwo\r\n'),
        ]
        for name, before, keys, after in scenarios:
            with self.subTest(scenario=name):
                expected = after.encode()
                replay = keys + ':w<Return>'
                if REFERENCE:
                    original = self.file(f'{name}-original.txt', before)
                    headless(self.cwd, replay, original, reference=True)
                    self.assertEqual(original.read_bytes(), expected, f'original Lava: {replay}')
                if not REFERENCE_ONLY:
                    copy = self.file(f'{name}.txt', before)
                    headless(self.cwd, replay, copy)
                    self.assertEqual(copy.read_bytes(), expected, f'Copper: {replay}')
                    frame = headless(self.cwd, '', copy)
                    for line in after.splitlines():
                        self.assertIn(line, frame)


class Headless(Fixture):
    def test_which_key_uses_a_separate_paged_surface(self):
        sample = self.file('motion', 'one\ntwo\nthree\n')
        def show(keys, width=100):
            return headless(self.cwd, keys, sample, cols=width, rows=12)
        first = show('<Space>', 52)
        self.assertIn('Which-Key', first)
        self.assertIn('+buffer', first)
        self.assertEqual(first.splitlines()[-1].strip(), '')
        second = show('<Space><Tab>', 52)
        self.assertNotEqual(first, second)
        self.assertEqual(first, show('<Space><Tab><S-Tab>', 52))
        self.assertEqual(first, show('<Space>c<BackSpace>', 52))
        self.assertNotIn('Which-Key', show('<Space>c<Escape>'))
        self.assertIn('Emacs', show('<C-x>'))
        self.assertIn('Ln 1, Col 1', show('Ggg'))
        self.assertIn('k -> Start an empty buffer', show(':map <lt>Space>fk enew<Return><Space>f'))
        self.assertIn('Request completions', show('<Space>c'))
        self.assertNotIn('Request completions', show(':disable lsp<Return><Space>c'))

    def test_minibuffer_sources_and_key_lookup(self):
        sample = self.file('alpha.fl', 'alpha beta\nALPHA\n')
        other = self.file('beta.fl', 'beta\n')
        def show(keys):
            return headless(self.cwd, keys, sample, other)
        panel = show(':')
        count = re.search(r'Completions \(1/(\d+)\)', panel)
        self.assertGreater(int(count[1]), 150)
        self.assertGreaterEqual(panel.count('[cmd]') + panel.count('[ex]'), 12)
        self.assertIn('ToggleTerm', show('<M-x>tog term'))
        self.assertIn('gd', show(':LspDef'))
        self.assertIn('live_grep', show(':Telescope '))
        self.assertRegex(show(':set rnu<Return>:set '), r'relativenumber +Current: true')
        self.assertIn('[buf]', show('<C-x>b'))
        self.assertIn('beta.fl', show('<C-x><C-f>bet'))
        self.assertIn('[hit]', show('/alpha'))
        self.assertIn('Ln 1, Col 1', show('/alpha<C-s><C-g>'))

    def test_multi_edit_query_and_snippet_fields(self):
        sample = self.file('word.fl', 'alpha alpha alphabet\n')
        frame = headless(self.cwd, '<Space>ma', sample)
        self.assertIn('[2 cursors]', frame)
        headless(self.cwd, '<Space>ma铜X<Escape>:w<Return>', sample)
        self.assertEqual(sample.read_text(), '铜X 铜X alphabet\n')
        keys = ':query-replace<Return>铜X<Return>z<Return>n!:w<Return>'
        headless(self.cwd, keys, sample)
        self.assertEqual(sample.read_text(), '铜X z alphabet\n')
        self.assertIn('Field 2', headless(self.cwd, ':Snippet fn<Return><Tab>', sample))

    def test_tree_toggle_key_and_open_command(self):
        sample = self.file('first.txt', 'content\n')
        self.file('neighbour.txt', 'another\n')
        self.assertIn('neighbour.txt', headless(self.cwd, '<Space>nt', sample))
        closed = headless(self.cwd, '<Space>nt<Escape><Space>nt', sample)
        self.assertNotIn('neighbour.txt', closed)
        opened = headless(self.cwd, ':Neotree<Return><Escape>:Neotree<Return>', sample)
        self.assertIn('neighbour.txt', opened)

    def test_extension_browser(self):
        locate = 'l/workspace_docs<Return>'
        frame = headless(self.cwd, locate + '<Return>')
        self.assertIn('disabled  workspace_docs', frame)
        help_page = headless(self.cwd, locate + 'K')
        self.assertIn(':Manual', help_page)
        self.assertIn('Open README.md', help_page)
        self.assertIn('depends on it', headless(self.cwd, 'l<Return>'))

    def test_session_roundtrip(self):
        sample = self.file('resume.txt', 'first\nsecond\nthird\n')
        def launch(keys, *paths):
            p = subprocess.run(
                [COPPER, '--headless', '--keys', keys, *paths], cwd=self.cwd,
                env=environment(self.base), timeout=8, check=True, capture_output=True)
            return p.stdout.decode()
        self.assertIn('Session saved', launch('j:SessionSave<Return>', sample))
        restored = launch('s')
        self.assertIn('resume.txt', restored)
        self.assertIn('Ln 2, Col 1', restored)
        self.assertIn('Session persistence disabled', headless(self.cwd, 's'))

    def test_static_extensions(self):
        self.file('README.md', 'project guide\n')
        self.assertIn('project guide', headless(self.cwd, '<Space>hM'))
        self.assertIn('extension disabled', headless(
            self.cwd, ':disable workspace_docs<Return>:Manual<Return>'))
        self.assertIn('project guide', headless(
            self.cwd, ':disable workspace_docs<Return>:enable workspace_docs<Return>:Manual<Return>'))
        sample = self.file('one.fl', 'alpha alpha alphabet\n')
        edited = headless(self.cwd, ':MCReplaceAll beta<Return>', sample)
        self.assertIn('beta beta alphabet', edited)
        self.assertIn('alpha alpha alphabet',
                      headless(self.cwd, ':MCReplaceAll beta<Return>u', sample))

    def test_cross_buffer_register_and_emacs_region(self):
        first = self.file('first', 'shared line\n')
        second = self.file('second', 'hello\n')
        headless(self.cwd, 'yy:bn<Return>p:w<Return>', first, second)
        self.assertEqual(second.read_text(), 'hello\nshared line\n')
        keys = '<C-z><C-Space><C-f><C-w><C-z>:w<Return>'
        headless(self.cwd, keys, second)
        self.assertEqual(second.read_text(), 'ello\nshared line\n')

    def test_cancelled_search_keeps_previous_pattern(self):
        file = self.file('search', 'alpha alpha\nbeta\nalpha\n')
        frame = headless(self.cwd, '/alpha<Return>/beta<Escape>n', file)
        self.assertIn('Ln 3, Col 1', frame)

    def test_quickfix_follows_encoded_path(self):
        self.file('code:100%.fl', 'before\nhitme here\n')
        frame = headless(self.cwd, '<Space>sghitme<C-q><Return>')
        self.assertIn('code:100%.fl', frame)
        self.assertIn('Ln 2, Col 1', frame)

    def test_independent_views_of_same_document(self):
        file = self.file('rows', ''.join(f'item{i:02}\n' for i in range(40)))
        frame = headless(self.cwd, ':vs<Return>G', file, rows=9)
        self.assertIn('item00', frame)
        self.assertIn('item39', frame)
        self.assertIn('Ln 40,', frame)

    def test_dashboard(self):
        frame = headless(self.cwd, '')
        for text in ('Quick Actions', 'Find File', 'Live Grep', 'Quit Lava'):
            self.assertIn(text, frame)
        for cols, rows in [(26, 8), (8, 3)]:
            small = headless(self.cwd, '', cols=cols, rows=rows)
            for line in small.splitlines():
                self.assertLessEqual(len(line), cols)

    def test_unsaved_edit_stays_in_memory(self):
        path = self.file('alpha.txt', 'record\n')
        frame = headless(self.cwd, 'iCOPPER', path)
        self.assertIn('INSERT', frame)
        self.assertIn('COPPERrecord', frame)
        self.assertIn('[+]', frame)
        self.assertEqual(path.read_bytes(), b'record\n')

    def test_split_and_switch(self):
        a = self.file('alpha.txt', 'PINEAPPLE\n')
        b = self.file('beta.txt', 'BLUEBERRY\n')
        split = f':vsplit<Space>{b}<Return>'
        frame = headless(self.cwd, split, a)
        self.assertTrue(any('PINEAPPLE' in row and 'BLUEBERRY' in row
                            for row in frame.splitlines()), frame)
        headless(self.cwd, split + ':bn<Return>iZ<Escape>:w<Return>', a)
        self.assertEqual(a.read_bytes(), b'ZPINEAPPLE\n')
        self.assertEqual(b.read_bytes(), b'BLUEBERRY\n')

    def test_buffer_preview_cancel(self):
        a = self.file('alpha.txt', 'CINNAMON\n')
        b = self.file('beta.txt', 'GINGER\n')
        keys = f':e<Space>{b}<Return><Space>bbalpha'
        preview = headless(self.cwd, keys, a)
        self.assertIn('CINNAMON', preview)
        frame = headless(self.cwd, keys + '<Escape>', a)
        self.assertIn('GINGER', frame)
        self.assertNotIn('CINNAMON', frame)
        self.assertIn('CINNAMON', headless(self.cwd, keys + '<Return>', a))

    def test_files_and_grep(self):
        self.file('pear.txt', 'seedless candidate\n')
        self.file('cherry.txt', 'orchard blossom\n')
        start = self.file('sample.txt', 'source\n')
        for keys in ('<Space>sfcherry', '<Space>sgblossom'):
            with self.subTest(keys=keys):
                frame = headless(self.cwd, keys + '<Return>', start)
                self.assertIn('orchard blossom', frame)
                self.assertNotIn('seedless candidate', frame)

    def test_control_bytes_are_not_replayed(self):
        file = self.file('unsafe.txt', 'before\x1b[2Jafter\n')
        self.assertIn('after', headless(self.cwd, '', file))
        self.assertEqual(file.read_bytes(), b'before\x1b[2Jafter\n')


class Display:
    """Reconstruct Copper's absolute-position ANSI deltas, including split reads."""

    def __init__(self):
        self.decoder = codecs.getincrementaldecoder('utf-8')()
        self.pending = ''
        self.x = self.y = 0
        self.cells = []

    def update(self, chunk, size):
        height, width = size
        if not self.cells or (len(self.cells), len(self.cells[0])) != size:
            self.cells = [[' '] * width for _ in range(height)]
        text = self.pending + self.decoder.decode(chunk)
        self.pending = ''
        i = 0
        while i < len(text):
            if text[i] == '\033':
                part = CSI.match(text, i)
                if not part:
                    self.pending = text[i:]
                    break
                seq = part[0]
                if seq.endswith('H'):
                    row, _, col = seq[2:-1].partition(';')
                    self.x, self.y = int(col or 1) - 1, int(row or 1) - 1
                elif seq == '\033[2J':
                    self.cells = [[' '] * width for _ in range(height)]
                i = part.end()
                continue
            ch = text[i]
            if ch >= ' ' and not unicodedata.combining(ch):
                wide = unicodedata.east_asian_width(ch) in 'FW'
                if 0 <= self.x < width and 0 <= self.y < height:
                    self.cells[self.y][self.x] = ch
                    if wide and self.x + 1 < width:
                        self.cells[self.y][self.x + 1] = ''
                self.x += 2 if wide else 1
            i += 1

    def visible(self):
        return '\n'.join(''.join(line) for line in self.cells).encode()


class Session:
    def __init__(self, master, slave, child, saved):
        self.master, self.slave, self.child, self.saved = master, slave, child, saved
        self.output = bytearray()
        self.display = Display()

    def send(self, data):
        self.output.clear()
        if os.write(self.master, data) != len(data):
            raise AssertionError('short PTY write')

    def until(self, token, timeout=8, *, absent=False):
        # Keep fragment boundaries invisible to the test. A multibyte glyph
        # or a cursor/style change can span several kernel writes.
        deadline = time.monotonic() + timeout
        while True:
            if absent:
                if token not in self.display.visible():
                    return
            elif token in self.output or token in self.display.visible():
                return
            left = deadline - time.monotonic()
            if left <= 0 or not select.select([self.master], [], [], left)[0]:
                raise AssertionError(f'PTY waiting for {token!r}; exit={self.child.poll()}, '
                                     f'screen={self.display.visible().decode()}')
            chunk = os.read(self.master, 65536)
            self.output.extend(chunk)
            self.display.update(chunk, termios.tcgetwinsize(self.slave))

    def restored(self):
        self.until(b'\x1b[?1049l')
        return self.child.wait(timeout=5)


@contextmanager
def session(path, *initial):
    master, slave = pty.openpty()
    try:
        termios.tcsetwinsize(slave, (30, 100))
        saved = termios.tcgetattr(slave)
        cmd = [COPPER, '-q', '--workspace', path.parent, path, *initial]
        with subprocess.Popen(cmd, stdin=slave, stdout=slave, stderr=slave,
                              cwd=path.parent, env=environment(path.parent.parent),
                              start_new_session=True) as proc:
            try:
                yield Session(master, slave, proc, saved)
            finally:
                if proc.poll() is None:
                    proc.terminate()
                    try:
                        proc.wait(timeout=3)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        proc.wait(timeout=3)
    finally:
        os.close(slave)
        os.close(master)


class Interactive(Fixture):
    def test_mouse_hits_document_cells(self):
        s = self.start()
        # Column nine is the third character after the six-cell gutter.
        s.send(b'\x1b[<0;9;1M\x1b[<0;9;1m')
        s.until(b'Ln 1, Col 3')
        s.send(b'x:wq\r')
        self.check_restored(s)
        self.assertEqual((self.cwd / 'session.txt').read_text(), 'bein\n')

    def test_live_startup_keys_and_minimal_delta(self):
        path = self.file('live.txt', 'start\n')
        s = self.enterContext(session(path, '--keys', 'A'))
        s.until(b'INSERT')
        s.send(b'Z')
        s.until(b'startZ')
        self.assertNotIn(b'\x1b[2J', s.output)
        self.assertLess(len(s.output), 100 * 30)
        s.send(b'\x1b')
        s.until(b'NORMAL')
        s.send(b':wq\r')
        self.check_restored(s)
        self.assertEqual(path.read_text(), 'startZ\n')

    def start(self):
        s = self.enterContext(session(self.file('session.txt', 'begin\n')))
        s.until(b'begin')
        self.assertIn(b'\x1b[?1049h', s.output)
        self.assertIn(b'\x1b[?2004h', s.output)
        self.assertFalse(termios.tcgetattr(s.slave)[3] & (termios.ECHO | termios.ICANON))
        return s

    def check_restored(self, s):
        self.assertEqual(s.restored(), 0)
        for mode in (b'?2004l', b'?1006l', b'?1002l', b'?25h'):
            self.assertIn(b'\x1b[' + mode, s.output)
        self.assertEqual(termios.tcgetattr(s.slave), s.saved)

    def test_resize_signal_cleanup(self):
        s = self.start()
        s.output.clear()
        termios.tcsetwinsize(s.slave, (17, 65))
        s.child.send_signal(signal.SIGWINCH)
        s.until(b'\x1b[17;1H')
        s.child.terminate()
        self.check_restored(s)

    def test_paste_escape_save_exit(self):
        s = self.start()
        s.send(b'i')
        s.until(b'INSERT')
        # Include Vim commands as literal text. Split a UTF-8 character
        # between writes to exercise the same decoder as a real terminal.
        payload = '铜:qa!'.encode()
        s.send(b'\x1b[200~' + payload[:1])
        time.sleep(0.04)
        s.send(payload[1:] + b'\x1b[201~')
        s.until(payload)
        s.send(b'\x1b')
        s.until(b'NORMAL')
        s.send(b':wq\r')
        self.check_restored(s)
        self.assertEqual((self.cwd / 'session.txt').read_bytes(), payload + b'begin\n')

    def test_theme_preview_cancel(self):
        s = self.start()
        mocha = b'48;2;30;30;46m'
        s.until(mocha)
        s.send(b':Telescope colorscheme\rtokyo')
        s.until(b'48;2;26;27;38m')
        s.send(b'\033')
        s.until(mocha)
        s.send(b':q!\r')
        self.check_restored(s)

    def test_terminal(self):
        s = self.start()
        s.send(b'\x1c')
        s.until(b'TERM-INSERT')
        # The shell must actually evaluate the command. Echoed input alone
        # cannot produce the contiguous marker or the side effect.
        s.send(b"echo $$ > marker; printf '%s%s\\n' COPPER _PTY\r")
        s.until(b'COPPER_PTY')
        pid = int((self.cwd / 'marker').read_text())
        self.assertTrue(Path(f'/proc/{pid}').is_dir())
        s.send(b'\x1c\x0e')
        s.until(b'TERM-NORMAL')
        s.send(b'\x1c')
        s.until(b'TERM-NORMAL', absent=True)
        s.send(b':qa!\r')
        self.check_restored(s)
        self.assertFalse(Path(f'/proc/{pid}').exists(), 'hidden shell not reaped')


class Linkage(unittest.TestCase):
    def test_linux_x86_64(self):
        elf = COPPER.read_bytes()[:20]
        self.assertEqual(elf[:6], b'\x7fELF\x02\x01')
        self.assertEqual(int.from_bytes(elf[18:20], 'little'), 62)
        table = subprocess.check_output(['readelf', '-dW', COPPER],
                                        env={'LC_ALL': 'C'}, text=True, timeout=5)
        deps = re.findall(r'\(NEEDED\).*?\[(.*?)\]', table)
        self.assertEqual(deps, [], table)
        headers = subprocess.check_output(['readelf', '-lW', COPPER],
                                           env={'LC_ALL': 'C'}, text=True, timeout=5)
        self.assertNotIn('INTERP', headers)
        print('DT_NEEDED:', deps, flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bin', type=Path, default=COPPER)
    parser.add_argument('--reference', type=Path)
    parser.add_argument('--reference-only', action='store_true')
    options, cases = parser.parse_known_args()
    COPPER = options.bin.resolve()
    REFERENCE_ONLY = options.reference_only
    if options.reference:
        REFERENCE = options.reference.resolve()
    if REFERENCE_ONLY:
        if not REFERENCE:
            parser.error('--reference-only requires --reference')
        cases = ['Replay']
    elif not COPPER.is_file():
        parser.error(f'build the editor first: {COPPER}')
    unittest.main(argv=[sys.argv[0], *cases], verbosity=2)

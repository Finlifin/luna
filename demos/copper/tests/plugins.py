#!/usr/bin/env python3
"""Copper/Lava plugin acceptance, Linux x86-64 and Python 3.11+.

    python3 -B demos/copper/tests/plugins.py --bin target/copper/lava -v

Git cases use local Git to create and inspect a disposable repository.
No remotes or LSP servers are used.
"""

import argparse
from pathlib import Path
import re
import subprocess
import sys
import termios
import unittest

import accept


def colors(frame, text, channel):
    """Resolve the foreground (38) or background (48) of every fixture cell."""
    token = re.compile(rf'(?:^|;){channel};2;(\d+);(\d+);(\d+)(?:;|$)')
    style = None
    runs, cells = [], []
    for part in re.split(f'({accept.CSI.pattern})', frame):
        if not part.startswith('\033'):
            runs.append(part)
            cells.extend([style] * len(part))
        elif part.endswith('m'):
            rgb = token.search(part[2:-1])
            if rgb:
                style = tuple(map(int, rgb.groups()))
            elif part.startswith(('\033[0;', '\033[0m', '\033[m')):
                style = None
    start = ''.join(runs).index(text)
    return cells[start:start + len(text)]


class Plugins(accept.Fixture):
    def show(self, keys, *paths, ansi=False):
        # Keep frame dumps out of Oil, Spectre and Git listings.
        cmd = [accept.COPPER, '-q', '--workspace', self.cwd, '--headless',
               '--cols', '100', '--rows', '30', '--keys', keys]
        if ansi:
            cmd.append('--ansi')
        p = subprocess.run([*cmd, *paths], cwd=self.cwd, env=accept.environment(self.base),
                           stdin=subprocess.DEVNULL, capture_output=True, timeout=15)
        self.assertEqual(p.returncode, 0, f'{keys!r} {p.stderr[-500:]!r}')
        text = p.stdout.decode()
        if not ansi:
            self.assertNotIn('\033', text)
            self.assertEqual(len(text.splitlines()), 30)
        return text

    def test_dirvish_directory_arguments_and_fd(self):
        core = self.cwd / 'src' / 'core'
        core.mkdir(parents=True, exist_ok=True)
        (core / 'engine.fl').write_text('engine preview text\n')
        for keys, args in [('', ['.']), (':e src<Return>', []), (':Ex src<Return>', []),
                           (':Ranger src<Return>', []), (':Explore src<Return>', [])]:
            with self.subTest(keys=keys):
                frame = self.show(keys, *args)
                self.assertIn('Dirvish', frame)
                self.assertIn('Preview', frame)
        for keys in ('-F<Return>/engine<Return>', '-gfengine<Return>',
                     ':DirvishFd . engine<Return>', '<Space>fFengine<Return>'):
            with self.subTest(keys=keys):
                frame = self.show(keys)
                self.assertIn('fd:engine', frame)
                self.assertIn('src/core/engine.fl', frame)
                self.assertIn('engine preview text', frame)
                self.assertIn(str(core), self.show(keys + 'gd'))
                self.assertIn('NORMAL', self.show(keys + '<Return>'))

    def test_telescope_and_dirvish_fd_respect_nested_ignores(self):
        (self.cwd / '.gitignore').write_text('build/\n*.tmp\n')
        for name in ('build', 'lib'):
            (self.cwd / name).mkdir(exist_ok=True)
        (self.cwd / 'lib/.gitignore').write_text('!keep.tmp\n')
        for name in ('lib/keep.tmp', 'lib/discard.tmp', 'build/ignore.txt'):
            (self.cwd / name).write_text('sample\n')
        for keys in ('<Space>sf', '-F<Return>'):
            frame = self.show(keys)
            self.assertIn('lib/keep.tmp', frame)
            self.assertNotIn('discard.tmp', frame)
            self.assertNotIn('ignore.txt', frame)

    def test_autopairs_default_toggle_skip_and_delete(self):
        cases = [
            ('i(铜', '(铜)'),
            ('i(a)b', '(a)b'),
            ('i[<BackSpace>x', 'x'),
            (':AutopairsToggle<Return>i(', '('),
            (':AutopairsToggle<Return>:AutopairsToggle<Return>i{', '{}'),
            (':disable autopairs<Return>i[', '['),
            (':disable autopairs<Return>:enable autopairs<Return>i[', '[]'),
        ]
        for i, (keys, expected) in enumerate(cases):
            with self.subTest(keys=keys):
                path = self.file(f'pairs{i}.fl', '\n')
                self.show(keys + '<Escape>:w<Return>', path)
                self.assertEqual(path.read_text(), expected + '\n')

    def test_colorizer_and_rainbow_are_independent(self):
        path = self.file('paint.fl', 'start\nvalue = ([{}])\ncolor = #1234AB\n')

        def inspect(keys):
            frame = self.show(keys, path, ansi=True)
            return colors(frame, '#1234AB', 48), colors(frame, '([{}])', 38)

        swatch, nested = inspect('')
        self.assertEqual(swatch, [(18, 52, 171)] * 7)
        self.assertNotIn(None, nested)
        self.assertEqual(nested, nested[::-1])
        self.assertEqual(len(set(nested)), 3)
        plain, still_nested = inspect(':ColorizerToggle<Return>')
        self.assertNotIn((18, 52, 171), plain)
        self.assertEqual(still_nested, nested)
        still_color, flat = inspect(':RainbowToggle<Return>')
        self.assertEqual(still_color, swatch)
        self.assertNotEqual(flat, nested)
        self.assertEqual(inspect('<Space>uc<Space>ur'), (plain, flat))
        self.assertEqual(inspect('<Space>uc<Space>ur<Space>uc<Space>ur'), (swatch, nested))
        self.assertEqual(inspect(':disable colorizer<Return>'), (plain, flat))

    def test_fold_commands_and_normal_keys(self):
        source = 'fn alpha() {\n    inside_one();\n}\n\nfn beta() {\n    inside_two();\n}\nend_marker\n'
        path = self.file('regions.rs', source)
        for keys in ('za', ':FoldToggle<Return>'):
            with self.subTest(toggle=keys):
                frame = self.show(keys, path)
                self.assertNotIn('inside_one', frame)
                self.assertIn('inside_two', frame)
                self.assertIn('inside_one', self.show(keys + keys, path))
        for close, reopen in [('zM', 'zR'), (':FoldAll<Return>', ':UnfoldAll<Return>')]:
            with self.subTest(close=close):
                folded = self.show(close, path)
                self.assertIn('end_marker', folded)
                self.assertNotIn('inside_one', folded)
                self.assertNotIn('inside_two', folded)
                opened = self.show(close + reopen, path)
                self.assertIn('inside_one', opened)
                self.assertIn('inside_two', opened)
        # Moving into a hidden line opens its fold even if two moves arrive
        # in a single batch and only the final cursor position is painted.
        moved = self.show('zMjk', path)
        self.assertIn('inside_one', moved)
        self.assertNotIn('inside_two', moved)
        self.show('zM:w<Return>', path)
        self.assertEqual(path.read_text(), source)

    def test_flash_labels_select_second_target_and_cancel(self):
        path = self.file('jump.txt', 'start\nneedle one\nneedle two\n')
        frame = self.show('gsneedle', path)
        self.assertIn('needleaone', frame)
        self.assertIn('needlestwo', frame)
        self.assertIn('Ln 1, Col 1', self.show('gsneedle<Escape>', path))
        self.assertIn('Ln 2, Col 1', self.show('gsneedlea', path))
        self.show('gsneedlesx:w<Return>', path)
        self.assertEqual(path.read_text().splitlines(), ['start', 'needle one', 'eedle two'])

    def test_status_segments_toggle_and_git_refresh(self):
        self.git('init', '--quiet', '--template=', '-b', 'copper-test')
        path = self.file('sample.fl', 'let value = 1;\n')
        self.assertIn('⚡', self.show('', path))
        self.assertNotIn('⚡', self.show('<Space>ul', path))
        self.assertIn('git:copper-test', self.show(':LualineRefresh<Return>', path))
        self.assertNotIn('git:copper-test', self.show(':LualineRefresh<Return>:disable lualine<Return>', path))

    def test_tablist_tracks_dirty_buffer(self):
        first = self.file('alpha.txt', 'first\n')
        second = self.file('beta.txt', 'second\n')

        def show(keys):
            return self.show(keys, first, second)

        self.assertNotIn('BUFFERS (2)', show(''))
        opened = show('<Space>bt:bn<Return>ix<Escape>')
        self.assertNotIn('TABS (', opened)
        self.assertIn('BUFFERS (2)', opened)
        self.assertIn('1: alpha.txt', opened)
        self.assertIn('2: beta.txt [+]', opened)
        tabs = show('<Space>bt:tabnew<Return>')
        self.assertIn('TABS (2)', tabs)
        self.assertIn('BUFFERS (3)', tabs)
        self.assertNotIn('BUFFERS (2)', show('<Space>bt<Space>tl'))
        self.assertIn('BUFFERS (2)', show(':tablist open<Return>'))
        self.assertNotIn('BUFFERS (2)', show(':tablist open<Return>:tablist close<Return>'))
        self.assertEqual(second.read_text(), 'second\n')

    def test_noice_dismiss_recall_and_clear(self):
        path = self.file('notices.txt', 'back_to_document\n')
        notify = ':Notify warn amber<Return>:Notify error scarlet<Return>'
        dismissed = notify + '<Space>nd'
        frame = self.show(dismissed, path)
        self.assertNotIn('amber', frame)
        self.assertNotIn('scarlet', frame)
        self.assertIn('scarlet', self.show(dismissed + '<Space>nl', path))
        history = dismissed + '<Space>sn'
        frame = self.show(history, path)
        self.assertIn('*Notifications*', frame)
        self.assertRegex(frame, r'\[WARN\].*amber')
        self.assertRegex(frame, r'\[ERROR\].*scarlet')
        self.assertIn('Notification #2 [ERROR]', self.show(history + 'G<Return>', path))
        self.assertIn('No notifications recorded', self.show(history + 'd', path))
        self.assertIn('back_to_document', self.show(history + 'q', path))

    def test_lspconfig_lists_presets_without_starting_a_server(self):
        path = self.file('presets.fl', 'untouched\n')
        for keys in (':LspConfig<Return>', '<Space>cL', '<Space>cm'):
            with self.subTest(keys=keys):
                frame = self.show(keys, path)
                self.assertIn('*LspConfig*', frame)
                self.assertIn('Flurry', frame)
                self.assertIn('Rust', frame)
                self.assertIn('Python', frame)
        self.assertNotIn('*LspConfig*', self.show('<Space>cLjrq', path))
        self.assertEqual(path.read_text(), 'untouched\n')

    def test_oil_rename_requires_confirmation(self):
        original = self.file('sample.txt', 'keep contents\n')
        renamed = self.cwd / 'sample.txt.bak'
        preview = '<Space>foA.bak<Escape>:w<Return>'
        frame = self.show(preview)
        self.assertIn('Oil 1/1', frame)
        self.assertIn(renamed.name, frame)
        self.assertEqual(original.read_text(), 'keep contents\n')
        self.assertFalse(renamed.exists())
        self.assertIn('cancelled', self.show(preview + 'n'))
        self.assertEqual(list(self.cwd.iterdir()), [original])
        self.show(preview + 'y')
        self.assertEqual(list(self.cwd.iterdir()), [renamed])
        self.assertEqual(renamed.read_text(), 'keep contents\n')

    def test_oil_rejects_rename_of_open_buffer(self):
        original = self.file('active.txt', 'contents\n')
        frame = self.show('<Space>foA.bak<Escape>:w<Return>', original)
        self.assertIn('close affected file buffers', frame)
        self.assertEqual(list(self.cwd.iterdir()), [original])
        self.assertEqual(original.read_bytes(), b'contents\n')

    def test_tools_count_lines_filter_and_jump(self):
        first = self.file('first.txt', 'zero\nneedle here needle\nneedle there\n')
        second = self.file('second.txt', 'nothing\nneedle more\n')
        self.file('closed.txt', 'needle last\n')

        def show(keys):
            return self.show(keys, first, second)

        self.assertIn('Ln 2, Col 3', show(':goto-line 2:3<Return>'))
        self.assertIn('3 matches', show(':count-matches needle<Return>'))
        self.assertIn('Quickfix · 2 entries', show(':occur needle<Return>'))
        self.assertIn('Quickfix · 4 entries', show(':project-search needle<Return>'))
        opened = ':multi-occur needle<Return>'
        self.assertIn('Quickfix · 3 entries', show(opened))
        show(opened + ':quickfix-filter more<Return><Return>Ix<Escape>:w<Return>')
        self.assertEqual(second.read_text(), 'nothing\nxneedle more\n')

    def test_spectre_exclude_cancel_and_apply(self):
        paths = [self.file(f'{name}.txt', f'{name} needle\n') for name in ('alpha', 'beta', 'gamma')]
        query = '<Space>sRneedle<Return>rchange<Return>x'
        frame = self.show(query)
        self.assertIn('Spectre', frame)
        self.assertIn('[x]', frame)
        self.assertIn('[ ]', frame)
        self.assertIn('Apply', self.show(query + 'R'))
        self.show(query + 'Rn')
        for path in paths:
            self.assertEqual(path.read_text(), f'{path.stem} needle\n')
        self.assertIn('Replaced', self.show(query + 'Ry'))
        self.assertEqual(paths[0].read_text(), 'alpha needle\n')
        self.assertEqual(paths[1].read_text(), 'beta change\n')
        self.assertEqual(paths[2].read_text(), 'gamma change\n')

    def test_spectre_rejects_the_whole_batch_on_unsaved_edits(self):
        first = self.file('a.txt', 'needle\r\n')
        second = self.file('b.txt', 'needle\n')
        keys = 'iunsaved<Escape>:Spectre needle<Return>rnew<Return>Ry'
        self.assertIn('Unsaved', self.show(keys, second))
        self.assertEqual(first.read_bytes(), b'needle\r\n')
        self.assertEqual(second.read_bytes(), b'needle\n')

    def test_remote_profiles_do_not_shadow_the_task_key(self):
        # Only load the local profile list. Never select a connection.
        path = self.file('active.txt', 'workspace\n')
        self.file('profiles', 'labFolder ssh://lab.invalid/docs\n')
        load = ':RemoteProfiles profiles<Return>q'
        frame = self.show(load + '<Space>So', path)
        self.assertIn('Remote · SFTP', frame)
        self.assertIn('labFolder', frame)
        self.assertIn('ssh://lab.invalid/docs', frame)
        self.assertIn('Overseer', self.show(load + '<Space>ro', path))

    def test_overseer_requires_confirmation_and_can_rerun(self):
        marker = self.cwd / 'task.log'
        path = self.file('tasks.txt', 'workspace\n')
        cmd = ':OverseerRun printf T >> task.log'
        self.assertIn('interactive confirmation', self.show(cmd + '<Return>y', path))
        self.assertFalse(marker.exists())
        with accept.session(path) as s:
            s.until(b'NORMAL')
            s.send(cmd.encode() + b'\r')
            s.until(b'Run task?')
            self.assertFalse(marker.exists())
            s.send(b'n')
            s.until(b'Run task?', absent=True)
            self.assertFalse(marker.exists())
            s.send(cmd.encode() + b'\r')
            s.until(b'Run task?')
            s.send(b'y')
            s.until(b'#1 [SUCCESS]')
            self.assertEqual(marker.read_bytes(), b'T')
            s.send(b'q')
            s.until(b'[SUCCESS]', absent=True)
            s.send(b':OverseerRerun\r')
            s.until(b'Run task?')
            self.assertEqual(marker.read_bytes(), b'T')
            s.send(b'y')
            s.until(b'#2 [SUCCESS]')
            self.assertEqual(marker.read_bytes(), b'TT')
            s.send(b'q')
            s.until(b'[SUCCESS]', absent=True)
            s.send(b':OverseerRun false\r')
            s.until(b'Run task?')
            s.send(b'y')
            s.until(b'#3 [FAILURE]')
            self.assertEqual(marker.read_bytes(), b'TT')
            s.send(b'q:qa!\r')
            self.assertEqual(s.restored(), 0)
            self.assertEqual(termios.tcgetattr(s.slave), s.saved)

    def test_git_conflict_choices(self):
        source = 'before\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> side\nafter\n'
        for key, result in [('o', 'ours\n'), ('t', 'theirs\n'), ('B', 'ours\ntheirs\n'), ('0', '')]:
            with self.subTest(key=key):
                path = self.file(f'merge-{key}.txt', source)
                self.show(']x<Space>g' + key + ':w<Return>', path)
                self.assertEqual(path.read_text(), 'before\n' + result + 'after\n')

    def git(self, *args):
        env = accept.environment(self.base)
        env.update(GIT_CONFIG_NOSYSTEM='1', GIT_CEILING_DIRECTORIES=str(self.base))
        return subprocess.check_output(
            ['git', '-c', 'user.name=Copper', '-c', 'user.email=copper@example.invalid',
             '-c', 'core.hooksPath=/dev/null', *args], cwd=self.cwd, env=env,
            stdin=subprocess.DEVNULL, stderr=subprocess.PIPE, timeout=5)

    def test_magit_changes_the_index_only(self):
        self.git('init', '--quiet', '--template=')
        path = self.file('new.txt', 'first version\n')
        self.assertIn('Untracked', self.show('<Space>gg', path))
        staged = self.show('<C-x>gs', path)
        self.assertIn('Staged', staged)
        self.assertEqual(self.git('show', ':new.txt'), b'first version\n')
        self.show('<Space>ggu', path)
        self.assertEqual(self.git('ls-files'), b'')
        self.assertEqual(path.read_bytes(), b'first version\n')

    def test_gitsigns_stage_only_the_selected_hunk(self):
        self.git('init', '--quiet', '--template=')
        lines = [f'original{i:02d}\n' for i in range(25)]
        path = self.file('tracked.txt', ''.join(lines))
        self.git('add', '--', path.name)
        self.git('commit', '-q', '-m', 'Fixture')
        lines[2] = 'first_changed\n'
        expected_index = ''.join(lines).encode()
        lines[21] = 'second_changed\n'
        worktree = ''.join(lines).encode()
        path.write_bytes(worktree)
        self.assertIn('Ln 3, Col 1', self.show(']c', path))
        self.assertIn('Ln 22, Col 1', self.show(']c]c', path))
        self.assertIn('original02', self.show(']c<Space>gP', path))
        self.show(']c<Space>gs', path)
        self.assertEqual(self.git('show', ':tracked.txt'), expected_index)
        self.assertEqual(path.read_bytes(), worktree)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bin', type=Path, default=accept.COPPER)
    options, cases = parser.parse_known_args()
    accept.COPPER = options.bin.resolve(strict=True)
    unittest.main(argv=[sys.argv[0], *cases], verbosity=2)

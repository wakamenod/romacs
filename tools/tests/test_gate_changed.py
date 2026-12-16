"""What the small gate selects, from a real repository's history: what the
change since its base reaches (tools/lib/impact.py)."""
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'tools/lib'))
sys.path.insert(0, str(ROOT / 'tools/tests'))
import impact  # noqa: E402
import test_impact  # noqa: E402
GATE = runpy.run_path(str(ROOT / 'tools/gate'), run_name='gate')
changed_filter = GATE['changed_filter']
ONLY_STRUCTURAL = ' | '.join(impact.test_file(binary) for binary in impact.STRUCTURAL)


class ChangedFilter(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.repo = Path(temp.name)
        self.git('init', '-q', '-b', 'beta')
        test_impact.workspace(self.repo)
        # The copy of the selector the gate loads is the work tree's own.
        (self.repo / 'tools/lib').mkdir(parents=True)
        for name in ('impact.py', 'test_modules.py', 'python_tests.py'):
            (self.repo / 'tools/lib' / name).write_text((ROOT / 'tools/lib' / name).read_text())
        # The gate imports that copy, which writes its bytecode beside it
        # unless Python runs with -B; the tree ignores it, as this one must.
        (self.repo / '.gitignore').write_text('**/__pycache__/\n')
        self.git('add', '.')
        self.git('commit', '-q', '-m', 'base')

    def git(self, *args):
        # A throwaway fixture: no identity or signing key of the caller's.
        subprocess.run(['git', '-c', 'user.name=t', '-c', 'user.email=t@t', '-c', 'commit.gpgsign=false', *args],
                       cwd=self.repo, check=True)

    def write(self, *names):
        for name in names:
            path = self.repo / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text('x\n')

    def test_a_source_change_selects_its_package_its_dependents_and_the_structural_rules(self):
        self.write('crates/romacs-vm/src/gc.rs')
        selected = changed_filter(self.repo)
        self.assertIn('package(romacs-vm)', selected)
        self.assertIn('package(romacs-vm-gui)', selected)
        # Then the path-gated tests no path of the change calls for are left out.
        left = ' | '.join(impact.test_file(test) for test in sorted(impact.PATH_GATED))
        self.assertTrue(selected.endswith(f'{ONLY_STRUCTURAL}) & not ({left})'))

    def test_a_test_file_selects_its_binary_and_the_structural_rules(self):
        self.write('crates/romacs-vm/tests/quit_async.rs')
        self.assertEqual(changed_filter(self.repo), impact.test_file('romacs-vm::quit_async') + ' | ' + ONLY_STRUCTURAL)

    def test_docs_and_test_commands_select_no_rust_tests(self):
        self.write('doc/x.org', 'AGENTS.md', 'tools/tests/test_x.py',
                   'crates/romacs-vm-gui/harness/perfbench/readme.py')
        self.assertEqual(changed_filter(self.repo), '')

    def test_gate_changed_passes_without_launching_when_no_rust_test_is_reached(self):
        self.write('doc/x.org', 'crates/romacs-vm-gui/harness/perfbench/readme.py')
        out = subprocess.run([sys.executable, '-B', str(ROOT / 'tools/gate'), 'changed'],
                             cwd=self.repo, capture_output=True, text=True)
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertIn('no Rust test reached', out.stdout)
        req = subprocess.run([sys.executable, '-B', str(ROOT / 'tools/gate'), '--require', 'pkg::t', 'changed'],
                             cwd=self.repo, capture_output=True, text=True)
        self.assertEqual(req.returncode, 1, req.stdout + req.stderr)
        self.assertIn('required tests did not pass', req.stdout)

    def test_changed_runs_desktop_tests_in_the_selected_tree_without_cargo(self):
        self.write('tools/install-desktop')
        test = self.repo / 'tools/tests/test_install_desktop.py'
        test.parent.mkdir()
        test.write_text('import unittest\nclass Desktop(unittest.TestCase):\n    def test_icon(self): self.assertTrue(True)\n')
        self.git('add', '.')
        test.write_text(test.read_text().replace('assertTrue(True)', 'fail("broken icon")'))
        def invoke(*args):
            return subprocess.run([sys.executable, '-B', str(ROOT / 'tools/gate'), *args, 'changed'],
                                  cwd=self.repo, capture_output=True, text=True)
        # An unstaged selector must not bypass the staged test.
        selector = self.repo / 'tools/lib/impact.py'
        original = selector.read_text()
        selector.write_text(original + '\ndef python_files(paths): return []\n')
        passed = invoke('--staged')
        self.assertEqual(passed.returncode, 0, passed.stderr)
        self.assertIn('1/1 files passed', passed.stdout)
        selector.write_text(original)
        failed = invoke()
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn('broken icon', failed.stderr)
        self.assertNotIn('GREEN', failed.stdout)

    def test_renames_keep_both_sides_and_untracked_paths_keep_spaces(self):
        old = 'crates/romacs-vm/src/gc.rs'
        self.git('mv', old, 'new name.md')
        self.write('extra file.md')
        self.assertEqual(GATE['changed_names'](self.repo, staged=True), {old, 'new name.md'})
        self.assertEqual(GATE['changed_names'](self.repo), {old, 'new name.md', 'extra file.md'})

    def test_staged_changed_inspects_the_index_not_the_working_tree(self):
        # Staged quiet file + unstaged Rust edit: --staged sees only the quiet file.
        self.write('doc/x.org')
        self.git('add', 'doc/x.org')
        self.write('crates/romacs-vm/src/gc.rs')
        self.assertEqual(changed_filter(self.repo, staged=True), '')
        self.assertIn('package(romacs-vm)', changed_filter(self.repo))
        out = subprocess.run([sys.executable, '-B', str(ROOT / 'tools/gate'), '--staged', 'changed'],
                             cwd=self.repo, capture_output=True, text=True)
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertIn('no Rust test reached', out.stdout)
        # Staged Rust edit + unstaged worktree removal + unstaged Cargo.lock:
        # --staged sees only the staged Rust crate, not the unstaged Cargo.lock.
        self.git('add', 'crates/romacs-vm/src/gc.rs')
        (self.repo / 'crates/romacs-vm/src/gc.rs').unlink()
        self.write('Cargo.lock')
        staged = changed_filter(self.repo, staged=True)
        self.assertIsNotNone(staged)
        self.assertIn('package(romacs-vm)', staged)
        self.assertIsNone(changed_filter(self.repo))

    def test_a_base_leaves_out_what_came_before_it(self):
        self.git('checkout', '-q', '-b', 'trunk')
        self.write('Cargo.lock')
        self.git('add', '.')
        self.git('commit', '-q', '-m', 'unmappable, on trunk')
        self.git('checkout', '-q', '-b', 'lane')
        self.write('crates/romacs-vm/tests/quit_async.rs')
        self.assertIsNone(changed_filter(self.repo))
        self.assertIn('binary_id(romacs-vm::quit_async)', changed_filter(self.repo, 'trunk'))

    def test_a_clone_without_the_local_trunk_uses_origins(self):
        self.git('checkout', '-q', '-b', 'lane')
        self.git('update-ref', 'refs/remotes/origin/beta', 'beta')
        self.git('branch', '-q', '-D', 'beta')
        self.write('crates/romacs-vm/tests/quit_async.rs')
        self.assertIn('binary_id(romacs-vm::quit_async)', changed_filter(self.repo))

    def test_paths_select_as_the_same_change_in_a_repository_does(self):
        names = ['crates/romacs-vm/src/gc.rs', 'crates/romacs-vm/tests/quit_async.rs', 'doc/x.org']
        self.write(*names)
        self.assertEqual(GATE['filter_for'](names, self.repo), changed_filter(self.repo))
        self.assertIsNone(GATE['filter_for']([*names, 'Cargo.lock'], self.repo))

    def test_what_cannot_be_mapped_runs_everything(self):
        self.write('Cargo.lock')
        self.assertIsNone(changed_filter(self.repo))


if __name__ == '__main__':
    unittest.main()

"""Checkout desktop installation, destination protection and Exec quoting."""
import contextlib
import importlib.machinery
import importlib.util
import io
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

spec = importlib.util.spec_from_file_location("installer", _source := Path(__file__).resolve().parents[1] / "install-desktop", loader=importlib.machinery.SourceFileLoader("installer", str(_source)))
assert spec is not None and spec.loader is not None
installer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(installer)


class DesktopInstallTests(unittest.TestCase):
    def test_install_generates_every_exec_and_refuses_overwrite(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            prefix = root / 'prefix with spaces $value "quote \\slash'
            applications = root / "applications"
            with contextlib.redirect_stdout(io.StringIO()):
                installer.install(prefix, applications)
            launcher = prefix / "bin/romacs"
            desktop = applications / "romacs.desktop"
            original = desktop.read_bytes()
            self.assertEqual(launcher.resolve(), Path(__file__).resolve().parents[1] / "romacs")
            icon = root / 'icons/hicolor/scalable/apps/romacs.svg'
            assets = Path(__file__).resolve().parents[2] / 'crates/romacs-display-runtime/assets'
            for key in ('Name=Romacs', 'StartupWMClass=romacs', 'Icon=romacs'):
                self.assertIn(key, original.decode().splitlines())
                self.assertIn(key, (assets / 'romacs.desktop').read_text().splitlines())
            self.assertEqual(icon.read_bytes(), (assets / 'window-icon.svg').read_bytes())
            base = (assets / 'romacs.desktop').read_text().replace('Exec=romacs', 'Exec=' + installer.exec_quote(launcher))
            self.assertTrue(original.decode().startswith(base))
            entries = [line for line in original.decode().splitlines() if line.startswith("Exec=")]
            command = "Exec=" + installer.exec_quote(launcher)
            self.assertEqual(entries, [command + " %F", command + " --gnu-lisp", command + " --trace-latency"])
            with self.assertRaises(FileExistsError):
                installer.install(prefix, applications)
            self.assertEqual(desktop.read_bytes(), original)

    def test_existing_icon_theme_is_refreshed_on_install_and_replace(self):
        with tempfile.TemporaryDirectory() as temporary, contextlib.redirect_stdout(io.StringIO()):
            root = Path(temporary)
            theme = root / 'icons/hicolor'
            (theme / 'scalable/apps').mkdir(parents=True)
            os.utime(theme, (1, 1))
            for replace in (False, True):
                previous = int(theme.stat().st_mtime)
                installer.install(root, root / 'applications', replace=replace)
                self.assertGreater(int(theme.stat().st_mtime), previous)

    def test_packaged_runtime_tracks_switches_and_preserves_server_launcher(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            prefix = root / 'local'
            launcher = prefix / 'bin/romacs'
            launcher.parent.mkdir(parents=True)
            launcher.symlink_to(Path(sys.executable))
            data = root / 'desktop data'
            current = root / 'current'
            first, second = root / 'first', root / 'second'
            stage = _source.with_name('install-linux-desktop-assets.sh')
            for build in (first, second):
                subprocess.run(['bash', stage, build], check=True)
            current.symlink_to(first)
            args = [sys.executable, _source, '--prefix', prefix, '--runtime', current]
            env = dict(os.environ, XDG_DATA_HOME=str(data))
            subprocess.run(args, check=True, env=env, capture_output=True)
            entry = data / 'applications/romacs.desktop'
            icon = data / 'icons/hicolor/scalable/apps/romacs.svg'
            self.assertIn(f'Exec="{launcher}" %F', entry.read_text().splitlines())
            self.assertIn('Icon=romacs', entry.read_text().splitlines())
            self.assertIn(f'Exec="{launcher}" --trace-latency', entry.read_text().splitlines())
            self.assertTrue(icon.samefile(first / 'share' / icon.relative_to(data)))
            (root / 'next').symlink_to(second)
            (root / 'next').replace(current)
            self.assertTrue(icon.samefile(second / 'share' / icon.relative_to(data)))
            subprocess.run([*args, '--replace'], check=True, env=env, capture_output=True)
            self.assertEqual(launcher.readlink(), Path(sys.executable))

    def test_replace_cannot_write_into_the_runtime_itself(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            stage = _source.with_name('install-linux-desktop-assets.sh')
            subprocess.run(['bash', stage, root], check=True)
            launcher = root / 'bin/romacs'
            launcher.parent.mkdir()
            launcher.symlink_to(Path(sys.executable))
            share = root / 'share'
            current = root / 'current'
            current.symlink_to(root)
            with self.assertRaisesRegex(ValueError, 'overlaps'):
                installer.install(root, share / 'applications', replace=True, runtime=current)
            self.assertTrue((share / 'icons/hicolor/scalable/apps/romacs.svg').is_file())
            self.assertIn('Exec=romacs %F', (share / 'applications/romacs.desktop').read_text())

    def test_invalid_runtime_leaves_existing_integration_alone(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            desktop = root / 'applications/romacs.desktop'
            desktop.parent.mkdir()
            desktop.write_text('custom')
            launcher = root / 'bin/romacs'
            launcher.parent.mkdir()
            launcher.symlink_to(Path(sys.executable))
            with self.assertRaises(FileNotFoundError):
                installer.install(root, desktop.parent, replace=True, runtime=root / 'missing')
            self.assertEqual(desktop.read_text(), 'custom')
            self.assertFalse((root / 'icons').exists())

    def test_preserves_an_existing_icon(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            icon = root / 'icons/hicolor/scalable/apps/romacs.svg'
            icon.parent.mkdir(parents=True)
            icon.write_text('custom icon')
            with self.assertRaises(FileExistsError):
                installer.install(root, root / 'applications')
            self.assertEqual(icon.read_text(), 'custom icon')
            self.assertFalse((root / 'bin/romacs').exists())

    def test_invalid_exec_prefix_is_refused_before_writing(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for name in ("bad\nline", "bad\rline", "bad%field"):
                with self.subTest(name=name), self.assertRaises(ValueError):
                    installer.install(root / name, root / "applications")
                self.assertFalse((root / name).exists())
            with self.assertRaises(ValueError):
                installer.exec_quote("bad\x00path")


if __name__ == "__main__":
    unittest.main()

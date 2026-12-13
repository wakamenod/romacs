"""The curl installer against a local release: verification, replacement,
removal, refusals, multi-distro package selection, terminal styling, and
CEF runtime setup under a private HOME."""
import hashlib
import fcntl
import io
import os
from pathlib import Path
import platform
import pty
import select
import shutil
import subprocess
import tarfile
import tempfile
import termios
import time
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / 'install.sh'
NAME = f'romacs-{platform.machine()}-linux'
# Stands in for the binary: records its arguments and succeeds.
STUB = '#!/bin/sh\nprintf "%s\\n" "$*" >>"$HOME/romacs-calls"\n'
CORE_LIBS = (
    'libfontconfig.so.1', 'libfreetype.so.6', 'libz.so.1', 'libwayland-client.so.0',
    'libxkbcommon.so.0', 'libvulkan.so.1', 'libX11.so.6', 'libX11-xcb.so.1',
    'libxcb.so.1', 'libXi.so.6', 'libxkbcommon-x11.so.0',
)
CEF_LIBS = (
    'libnss3.so', 'libnspr4.so', 'libatk-1.0.so.0', 'libatk-bridge-2.0.so.0',
    'libcups.so.2', 'libdrm.so.2', 'libgbm.so.1', 'libasound.so.2',
    'libdbus-1.so.3', 'libXcomposite.so.1', 'libXdamage.so.1', 'libXfixes.so.3',
    'libXrandr.so.2', 'libpango-1.0.so.0', 'libcairo.so.2', 'libatspi.so.0',
)


def release(root, damaged=False, name=NAME, extra_checksums=()):
    """Write a release under ROOT/latest/download and return ROOT."""
    tree = root / 'tree' / name
    (tree / 'bin').mkdir(parents=True)
    for program in ('romacs', 'romacs-mcp', 'romacs-relay'):
        (tree / 'bin' / program).write_text(STUB)
        (tree / 'bin' / program).chmod(0o755)
    for path in ('share/applications/romacs.desktop', 'share/icons/hicolor/scalable/apps/romacs.svg'):
        (tree / path).parent.mkdir(parents=True)
        (tree / path).write_text('Exec=romacs %F\n')
    out = root / 'latest/download'
    out.mkdir(parents=True, exist_ok=True)
    archive = out / f'{name}.tar.gz'
    with tarfile.open(archive, 'w:gz') as tar:
        tar.add(tree, arcname=name)
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    lines = [f'{digest}  {name}.tar.gz'] + list(extra_checksums)
    (out / 'SHA256SUMS').write_text('\n'.join(lines) + '\n')
    if damaged:
        archive.write_bytes(archive.read_bytes()[:64])
    return root


def cef_archive(root, layout='split', name='cef_mock.tar.gz', payload=b'fake-libcef', mode='w:gz'):
    """Build a mock CEF tarball (split or flat) and return (path, sha256)."""
    stage = root / f'cef-src-{name}'
    if layout == 'split':
        top = stage / 'cef_binary_158.0.7_linux64_minimal'
        (top / 'Release').mkdir(parents=True)
        (top / 'Resources').mkdir(parents=True)
        (top / 'Release/libcef.so').write_bytes(payload)
        (top / 'Resources/icudtl.dat').write_bytes(b'fake-icu')
        (top / 'LICENSE.txt').write_text('BSD-3-Clause\n')
        (top / 'CMakeLists.txt').write_text('# excluded from split runtime\n')
        add_target, arcname = top, top.name
    else:
        top = stage / 'cef-flat'
        top.mkdir(parents=True)
        (top / 'libcef.so').write_bytes(payload)
        (top / 'icudtl.dat').write_bytes(b'fake-icu')
        add_target, arcname = top, top.name
    archive = root / name
    with tarfile.open(archive, mode) as tar:
        tar.add(add_target, arcname=arcname)
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    return archive, digest


def truncated_cef_tar(root):
    """An uncompressed CEF tarball cut inside its last member: tar fails
    after a valid runtime is already on disk.  Return (path, sha256)."""
    archive = root / 'cef-truncated.tar'
    top = 'cef_binary_truncated'

    def add(tar, name, data=None):
        info = tarfile.TarInfo(name)
        if data is None:
            info.type = tarfile.DIRTYPE
            info.mode = 0o755
            tar.addfile(info)
        else:
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))

    with tarfile.open(archive, 'w', format=tarfile.GNU_FORMAT) as tar:
        add(tar, top)
        add(tar, f'{top}/Release')
        add(tar, f'{top}/Release/libcef.so', b'fake-libcef')
        add(tar, f'{top}/Resources')
        add(tar, f'{top}/Resources/icudtl.dat', b'fake-icu')
        add(tar, f'{top}/filler', os.urandom(256 * 1024))
    data = archive.read_bytes()
    archive.write_bytes(data[:len(data) - 128 * 1024])
    return archive, hashlib.sha256(archive.read_bytes()).hexdigest()


def make_ldconfig_stub(path, present_libs):
    """Write an executable ldconfig stub that prints PRESENT_LIBS for -p."""
    lines = '\n'.join(f'\t{lib} (libc6,x86-64) => /usr/lib/{lib}' for lib in present_libs)
    path.write_text(f'#!/bin/sh\ncat <<\'EOF\'\n{lines}\nEOF\n')
    path.chmod(0o755)
    return path


def make_os_release(path, content):
    path.write_text(content)
    return path


def stub(directory, name, body):
    """Write an executable shell script NAME under DIRECTORY."""
    directory.mkdir(exist_ok=True)
    path = directory / name
    path.write_text(f'#!/bin/sh\n{body}')
    path.chmod(0o755)
    return path


def path_without(root, path, *names):
    """PATH with the commands NAMES gone: each directory that holds one is
    mirrored under ROOT by symlinks to everything else."""
    parts = []
    for index, entry in enumerate(path.split(os.pathsep)):
        directory = Path(entry)
        if not any((directory / name).exists() for name in names):
            parts.append(entry)
            continue
        mirror = root / f'path-{"-".join(names)}-{index}'
        mirror.mkdir()
        for item in directory.iterdir():
            if item.name not in names:
                try:
                    (mirror / item.name).symlink_to(item)
                except OSError:
                    pass
        parts.append(str(mirror))
    return os.pathsep.join(parts)


@unittest.skipUnless(platform.system() == 'Linux', 'the Linux installer runs on Linux')
class InstallTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.home = self.root / 'my home'
        self.home.mkdir()
        self.prefix = self.home / '.local/opt' / NAME
        # A non-root user whose sudo refuses, whatever the host: a test
        # that wants root or a working sudo puts its own stub first.
        defaults = self.root / 'defaults'
        stub(defaults, 'id', 'echo 1000\n')
        stub(defaults, 'sudo', f'echo "$*" >>"{self.root}/unexpected-sudo"\nexit 1\n')
        self.base_path = f'{defaults}{os.pathsep}{os.environ["PATH"]}'

    def run_script(self, *args, releases=None, path=None, env_extra=None):
        environment = {
            'HOME': str(self.home),
            'PATH': path or self.base_path,
            'TMPDIR': str(self.root),
            'ROMACS_RELEASES': f'file://{releases or self.good}',
        }
        if env_extra:
            environment.update(env_extra)
        # A new session has no controlling terminal, so no prompt can
        # reach the runner's /dev/tty.
        return subprocess.run(
            ['bash', '-s', '--', *args],
            input=SCRIPT.read_bytes(),
            env=environment,
            capture_output=True,
            cwd=self.root,
            start_new_session=True,
        )

    def run_script_pty(self, *args, env_extra=None):
        """Run install.sh with stdout/stderr attached to a real PTY."""
        master, slave = pty.openpty()
        environment = {
            'HOME': str(self.home),
            'PATH': self.base_path,
            'TMPDIR': str(self.root),
            'TERM': 'xterm-256color',
            'ROMACS_RELEASES': f'file://{self.good}',
        }
        if env_extra:
            environment.update(env_extra)
        proc = subprocess.Popen(
            ['bash', str(SCRIPT), *args],
            stdin=subprocess.DEVNULL,
            stdout=slave,
            stderr=slave,
            env=environment,
            close_fds=True,
            cwd=self.root,
            start_new_session=True,
        )
        os.close(slave)
        chunks = []
        try:
            while True:
                ready, _, _ = select.select([master], [], [], 0.2)
                if ready:
                    try:
                        data = os.read(master, 4096)
                    except OSError:
                        break
                    if not data:
                        break
                    chunks.append(data)
                elif proc.poll() is not None:
                    break
        finally:
            os.close(master)
        proc.wait(timeout=15)
        return proc.returncode, b''.join(chunks)

    @property
    def good(self):
        path = self.root / 'good'
        return path if path.exists() else release(path)

    def test_installs_links_and_runs_nothing(self):
        # Downloading, checking and unpacking is all: the first start
        # prepares the startup image and the Lisp compiles in the background.
        for args in ((), ('--no-compile',)):
            run = self.run_script(*args)
            self.assertEqual(run.returncode, 0, run.stderr)
            for program in ('romacs', 'romacs-mcp', 'romacs-relay'):
                self.assertEqual((self.home / '.local/bin' / program).resolve(), self.prefix / 'bin' / program)
            self.assertTrue((self.home / '.local/share/applications/romacs.desktop').exists())
            self.assertFalse((self.home / 'romacs-calls').exists(), 'the installer ran the binary')
        entry = (self.home / '.local/share/applications/romacs.desktop').read_text()
        self.assertEqual(entry, f'Exec="{self.home}/.local/bin/romacs" %F\n')

    def test_desktop_and_icon_follow_the_data_home(self):
        xdg = self.root / 'desktop data'
        default = self.home / '.local/share'
        for value, data in ((str(xdg), xdg), ('relative', default)):
            with self.subTest(value=value):
                env = {'XDG_DATA_HOME': value}
                run = self.run_script('--no-cef', env_extra=env)
                self.assertEqual(run.returncode, 0, run.stderr)
                desktop = data / 'applications/romacs.desktop'
                icon = data / 'icons/hicolor/scalable/apps/romacs.svg'
                self.assertTrue(desktop.is_file())
                self.assertEqual(icon.read_bytes(), (self.prefix / 'share/icons/hicolor/scalable/apps/romacs.svg').read_bytes())
                run = self.run_script('--uninstall', env_extra=env)
                self.assertEqual(run.returncode, 0, run.stderr)
                self.assertFalse(desktop.exists())
                self.assertFalse(icon.exists())

    def test_upgrade_moves_legacy_desktop_files_to_xdg(self):
        xdg = self.root / 'desktop data'
        env = {'XDG_DATA_HOME': str(xdg)}
        old = self.home / '.local/share'
        files = ['applications/romacs.desktop', 'icons/hicolor/scalable/apps/romacs.svg']
        self.assertEqual(self.run_script('--no-cef').returncode, 0)
        expected = {p: (old / p).read_bytes() for p in files}
        stubs = self.root / 'interrupt'
        stub(stubs, 'update-desktop-database', 'kill -INT $PPID\n')
        run = self.run_script('--no-cef', path=f'{stubs}{os.pathsep}{self.base_path}', env_extra=env)
        self.assertEqual(run.returncode, 130, run.stderr)
        for path, data in expected.items():
            self.assertEqual((old / path).read_bytes(), data)
            self.assertFalse((xdg / path).exists())
        for _ in range(2):
            run = self.run_script('--no-cef', env_extra=env)
            self.assertEqual(run.returncode, 0, run.stderr)
            for path, data in expected.items():
                self.assertEqual((xdg / path).read_bytes(), data)
                self.assertFalse((old / path).exists())

    def test_legacy_install_does_not_own_custom_xdg_files(self):
        xdg = self.root / 'desktop data'
        env = {'XDG_DATA_HOME': str(xdg)}
        self.assertEqual(self.run_script('--no-cef').returncode, 0)
        old = self.home / '.local/share'
        files = ['applications/romacs.desktop', 'icons/hicolor/scalable/apps/romacs.svg']
        for path in files:
            (xdg / path).parent.mkdir(parents=True)
            (xdg / path).write_text('my file')
        run = self.run_script('--no-cef', env_extra=env)
        self.assertNotEqual(run.returncode, 0)
        for path in files:
            self.assertEqual((xdg / path).read_text(), 'my file')
            self.assertTrue((old / path).exists())
        run = self.run_script('--uninstall', env_extra=env)
        self.assertEqual(run.returncode, 0, run.stderr)
        for path in files:
            self.assertEqual((xdg / path).read_text(), 'my file')
            self.assertFalse((old / path).exists())

    def test_legacy_uninstall_keeps_everything_if_comparison_fails(self):
        env = {'XDG_DATA_HOME': str(self.root / 'desktop data')}
        self.assertEqual(self.run_script('--no-cef').returncode, 0)
        (self.prefix / 'kept').write_text('still here\n')
        before = self.installed_state()
        missing = path_without(self.root, self.base_path, 'cmp')
        broken = self.root / 'broken'
        stub(broken, 'cmp', 'case "$3" in *.svg) exit 2 ;; esac\n'
             f'exec "{shutil.which("cmp")}" "$@"\n')
        for path in [missing, f'{broken}{os.pathsep}{self.base_path}']:
            with self.subTest(missing=path == missing):
                run = self.run_script('--uninstall', path=path, env_extra=env)
                self.assertNotEqual(run.returncode, 0)
                self.assertIn(b'cmp', run.stderr)
                for program in ('romacs-mcp', 'romacs-relay'):
                    self.assertEqual((self.home / '.local/bin' / program).resolve(), self.prefix / 'bin' / program)
                self.assertEqual(self.installed_state(), before)

    def test_a_reinstall_leaves_nothing_of_the_old_tree(self):
        self.run_script('--no-compile')
        (self.prefix / 'stale').write_text('old\n')
        self.assertEqual(self.run_script('--no-compile').returncode, 0)
        self.assertFalse((self.prefix / 'stale').exists())
        self.assertEqual(sorted(p.name for p in self.prefix.parent.iterdir()), [NAME])

    def test_a_damaged_download_changes_nothing(self):
        self.run_script('--no-compile')
        (self.prefix / 'kept').write_text('still here\n')
        run = self.run_script('--no-compile', releases=release(self.root / 'bad', damaged=True))
        self.assertEqual(run.returncode, 1)
        self.assertIn(b'nothing was installed', run.stderr)
        self.assertTrue((self.prefix / 'kept').exists())

    def test_a_failed_placement_restores_the_old_tree(self):
        self.run_script('--no-compile')
        (self.prefix / 'kept').write_text('still here\n')
        stubs = self.root / 'stubs'
        stubs.mkdir()
        (stubs / 'mv').write_text(f'#!/bin/sh\nfor a; do case $a in *.romacs-new*/{NAME}) exit 1 ;; esac; done\n'
                                  'exec /usr/bin/mv "$@"\n')
        (stubs / 'mv').chmod(0o755)
        run = self.run_script('--no-compile', path=f'{stubs}:{self.base_path}')
        self.assertEqual(run.returncode, 1, run.stderr)
        self.assertTrue((self.prefix / 'kept').exists())
        self.assertEqual(sorted(p.name for p in self.prefix.parent.iterdir()), [NAME])

    def test_a_foreign_launcher_is_left_alone(self):
        launcher = self.home / '.local/bin/romacs'
        launcher.parent.mkdir(parents=True)
        launcher.write_text('mine\n')
        run = self.run_script('--no-compile')
        self.assertEqual(run.returncode, 1)
        self.assertIn(b'already exists', run.stderr)
        self.assertEqual(self.run_script('--uninstall').returncode, 0)
        self.assertEqual(launcher.read_text(), 'mine\n')

    def test_foreign_companion_is_preserved(self):
        relay = self.home / '.local/bin/romacs-relay'
        relay.parent.mkdir(parents=True)
        relay.symlink_to('elsewhere')
        self.assertNotEqual(self.run_script('--no-cef').returncode, 0)
        self.assertFalse(self.prefix.exists())
        self.assertEqual(self.run_script('--uninstall').returncode, 0)
        self.assertEqual(os.readlink(relay), 'elsewhere')

    def test_uninstall_removes_only_what_it_placed(self):
        self.run_script('--no-compile')
        init = self.home / '.config/romacs/init.el'
        init.parent.mkdir(parents=True)
        init.write_text(';; mine\n')
        self.assertEqual(self.run_script('--uninstall').returncode, 0)
        self.assertFalse(self.prefix.exists())
        for program in ('romacs', 'romacs-mcp', 'romacs-relay'):
            self.assertFalse((self.home / '.local/bin' / program).is_symlink())
        self.assertFalse((self.home / '.local/share/applications/romacs.desktop').exists())
        self.assertTrue(init.exists())

    def test_an_unknown_argument_refuses_before_any_work(self):
        run = self.run_script('--nope')
        self.assertEqual(run.returncode, 1)
        self.assertFalse((self.home / '.local').exists())

    def test_distro_package_commands_and_vulkan_advice(self):
        cases = [
            ('arch', 'ID=arch\nPRETTY_NAME="Arch Linux"\n',
             'sudo pacman -S --needed fontconfig freetype2', 'vulkan-radeon'),
            ('arch-like', 'ID=omarchy\nID_LIKE=arch\nPRETTY_NAME="Omarchy"\n',
             'sudo pacman -S --needed fontconfig freetype2', 'vulkan-radeon'),
            ('debian', 'ID=ubuntu\nID_LIKE=debian\nPRETTY_NAME="Ubuntu 24.04 LTS"\n',
             'sudo apt-get update && sudo apt-get install -y libfontconfig1', 'mesa-vulkan-drivers'),
            ('fedora', 'ID=fedora\nPRETTY_NAME="Fedora Linux 42"\n',
             'sudo dnf install -y fontconfig freetype', 'dnf install mesa-vulkan-drivers'),
            ('rhel-like', 'ID=rocky\nID_LIKE="rhel centos fedora"\nPRETTY_NAME="Rocky Linux 9"\n',
             'sudo dnf install -y fontconfig freetype', 'dnf install mesa-vulkan-drivers'),
            ('opensuse', 'ID=opensuse-tumbleweed\nID_LIKE="opensuse suse"\nPRETTY_NAME="openSUSE Tumbleweed"\n',
             'sudo zypper --non-interactive install fontconfig libfreetype6', 'libvulkan_radeon'),
            ('void', 'ID=void\nPRETTY_NAME="Void Linux"\n',
             'sudo xbps-install -Sy fontconfig freetype', 'mesa-vulkan-radeon'),
        ]
        empty_ldconfig = make_ldconfig_stub(self.root / 'ldconfig-empty', ())
        full_ldconfig = make_ldconfig_stub(self.root / 'ldconfig-full', CORE_LIBS + CEF_LIBS)
        icd_dir = self.root / 'empty-icd'
        icd_dir.mkdir()
        (icd_dir / 'lvp_icd.x86_64.json').write_text('{}')

        for label, os_rel_text, expected_pkg_cmd, expected_gpu_hint in cases:
            with self.subTest(distro=label):
                os_rel = make_os_release(self.root / f'os-release-{label}', os_rel_text)
                # Missing core libraries -> prints distro-specific install command.
                missing = self.run_script(
                    '--no-cef',
                    env_extra={
                        'ROMACS_OS_RELEASE': str(os_rel),
                        'ROMACS_LDCONFIG': str(empty_ldconfig),
                        'ROMACS_CEF_SEARCH_PATH': str(self.root / 'no-cef'),
                    },
                )
                self.assertEqual(missing.returncode, 1)
                self.assertIn(expected_pkg_cmd.encode(), missing.stderr)

                # All core libraries present + only lavapipe ICD -> distro Vulkan advice.
                ok = self.run_script(
                    '--no-cef',
                    env_extra={
                        'ROMACS_OS_RELEASE': str(os_rel),
                        'ROMACS_LDCONFIG': str(full_ldconfig),
                        'ROMACS_VULKAN_ICD_DIR': str(icd_dir),
                        'ROMACS_CEF_SEARCH_PATH': str(self.root / 'no-cef'),
                    },
                )
                self.assertEqual(ok.returncode, 0, ok.stderr)
                self.assertIn(expected_gpu_hint.encode(), ok.stderr)

    def test_no_color_and_non_tty_formatting(self):
        ldconfig = make_ldconfig_stub(self.root / 'ldconfig-ok', CORE_LIBS + CEF_LIBS)
        extra = {
            'ROMACS_LDCONFIG': str(ldconfig),
            'ROMACS_CEF_SEARCH_PATH': str(self.root / 'no-cef'),
        }
        # Non-TTY stdout/stderr: zero ANSI escape codes, has banner & cheatsheet.
        piped = self.run_script('--no-cef', env_extra=extra)
        self.assertEqual(piped.returncode, 0, piped.stderr)
        self.assertNotIn(b'\x1b', piped.stdout)
        self.assertNotIn(b'\x1b', piped.stderr)
        self.assertIn(b'C-x w o', piped.stdout)
        self.assertIn(b'C-x C-a', piped.stdout)

        # Real PTY without NO_COLOR -> emits ANSI escapes.
        rc_color, out_color = self.run_script_pty('--no-cef', env_extra=extra)
        self.assertEqual(rc_color, 0, out_color)
        self.assertIn(b'\x1b[', out_color)

        # Real PTY with NO_COLOR=1 -> zero ANSI escapes.
        rc_plain, out_plain = self.run_script_pty('--no-cef', env_extra={**extra, 'NO_COLOR': '1'})
        self.assertEqual(rc_plain, 0, out_plain)
        self.assertNotIn(b'\x1b', out_plain)

    def test_existing_cef_detection_flat_and_split(self):
        ldconfig = make_ldconfig_stub(self.root / 'ldconfig-ok', CORE_LIBS + CEF_LIBS)
        bad_dir = self.root / 'cef-incomplete'
        bad_dir.mkdir()
        (bad_dir / 'libcef.so').write_bytes(b'only-lib')

        flat_dir = self.root / 'cef-flat'
        flat_dir.mkdir()
        (flat_dir / 'libcef.so').write_bytes(b'lib')
        (flat_dir / 'icudtl.dat').write_bytes(b'icu')

        split_dir = self.root / 'cef-split'
        (split_dir / 'Release').mkdir(parents=True)
        (split_dir / 'Resources').mkdir(parents=True)
        (split_dir / 'Release/libcef.so').write_bytes(b'lib')
        (split_dir / 'Resources/icudtl.dat').write_bytes(b'icu')

        for label, cef_dir in (('flat', flat_dir), ('split', split_dir)):
            with self.subTest(layout=label):
                run = self.run_script(
                    env_extra={
                        'ROMACS_LDCONFIG': str(ldconfig),
                        'ROMACS_CEF_SEARCH_PATH': f'{bad_dir}:{cef_dir}',
                    },
                )
                self.assertEqual(run.returncode, 0, run.stderr)
                self.assertIn(f'CEF runtime found at {cef_dir}'.encode(), run.stdout)

    def test_no_cef_flag_and_noninteractive_skip(self):
        ldconfig = make_ldconfig_stub(self.root / 'ldconfig-ok', CORE_LIBS + CEF_LIBS)
        xdg_data = self.root / 'xdg-data'
        cef_target = xdg_data / 'romacs/cef'
        base_env = {
            'XDG_DATA_HOME': str(xdg_data),
            'ROMACS_LDCONFIG': str(ldconfig),
            'ROMACS_CEF_SEARCH_PATH': str(cef_target),
            'ROMACS_CEF_URL': 'file:///nonexistent/should-not-download.tar.gz',
        }
        # --no-cef skips even with --yes.
        run = self.run_script('--yes', '--no-cef', env_extra=base_env)
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertFalse(cef_target.exists())
        self.assertIn(b'Skipping CEF browser runtime (--no-cef)', run.stdout)

        # Non-interactive without --with-cef or --yes also skips cleanly.
        run_auto = self.run_script(env_extra=base_env)
        self.assertEqual(run_auto.returncode, 0, run_auto.stderr)
        self.assertFalse(cef_target.exists())
        self.assertIn(b'Skipping CEF browser runtime', run_auto.stdout)

    def test_with_cef_installs_split_and_flat_tarballs_with_sha256(self):
        ldconfig = make_ldconfig_stub(self.root / 'ldconfig-ok', CORE_LIBS + CEF_LIBS)
        os_rel = make_os_release(self.root / 'os-deb', 'ID=debian\nPRETTY_NAME="Debian 13"\n')

        # Split layout tarball
        split_tar, split_sha = cef_archive(self.root, layout='split', name='cef-split.tar.gz')
        xdg_split = self.root / 'xdg-split'
        cef_split = xdg_split / 'romacs/cef'
        run = self.run_script(
            '--with-cef',
            env_extra={
                'XDG_DATA_HOME': str(xdg_split),
                'ROMACS_OS_RELEASE': str(os_rel),
                'ROMACS_LDCONFIG': str(ldconfig),
                'ROMACS_CEF_SEARCH_PATH': str(cef_split),
                'ROMACS_CEF_URL': f'file://{split_tar}',
                'ROMACS_CEF_SHA256': split_sha,
            },
        )
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertTrue((cef_split / 'Release/libcef.so').is_file())
        self.assertTrue((cef_split / 'Resources/icudtl.dat').is_file())
        self.assertTrue((cef_split / 'LICENSE.txt').is_file())
        self.assertFalse((cef_split / 'CMakeLists.txt').exists())
        self.assertIn(f'CEF runtime installed at {cef_split}'.encode(), run.stdout)

        # Flat layout tarball
        flat_tar, flat_sha = cef_archive(self.root, layout='flat', name='cef-flat.tar.gz')
        xdg_flat = self.root / 'xdg-flat'
        cef_flat = xdg_flat / 'romacs/cef'
        run_flat = self.run_script(
            '--with-cef',
            env_extra={
                'XDG_DATA_HOME': str(xdg_flat),
                'ROMACS_OS_RELEASE': str(os_rel),
                'ROMACS_LDCONFIG': str(ldconfig),
                'ROMACS_CEF_SEARCH_PATH': str(cef_flat),
                'ROMACS_CEF_URL': f'file://{flat_tar}',
                'ROMACS_CEF_SHA256': flat_sha,
            },
        )
        self.assertEqual(run_flat.returncode, 0, run_flat.stderr)
        self.assertTrue((cef_flat / 'libcef.so').is_file())
        self.assertTrue((cef_flat / 'icudtl.dat').is_file())

    def test_with_cef_rejects_sha256_mismatch(self):
        ldconfig = make_ldconfig_stub(self.root / 'ldconfig-ok', CORE_LIBS + CEF_LIBS)
        os_rel = make_os_release(self.root / 'os-fed', 'ID=fedora\nPRETTY_NAME="Fedora 42"\n')
        archive, _ = cef_archive(self.root, layout='split', name='cef-bad.tar.gz')
        xdg_data = self.root / 'xdg-bad'
        cef_target = xdg_data / 'romacs/cef'
        run = self.run_script(
            '--with-cef',
            env_extra={
                'XDG_DATA_HOME': str(xdg_data),
                'ROMACS_OS_RELEASE': str(os_rel),
                'ROMACS_LDCONFIG': str(ldconfig),
                'ROMACS_CEF_SEARCH_PATH': str(cef_target),
                'ROMACS_CEF_URL': f'file://{archive}',
                'ROMACS_CEF_SHA256': '0' * 64,
            },
        )
        # CEF is optional: Romacs stays installed, nothing is published.
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertTrue((self.prefix / 'bin/romacs').is_file())
        self.assertIn(b'SHA-256', run.stderr)
        self.assertIn(b'CEF was not installed', run.stderr)
        self.assertFalse(cef_target.exists())

    def test_interactive_cef_prompt_defaults_yes_and_respects_no(self):
        ldconfig = make_ldconfig_stub(self.root / 'ldconfig-ok', CORE_LIBS + CEF_LIBS)
        os_rel = make_os_release(self.root / 'os-deb', 'ID=debian\nPRETTY_NAME="Debian 13"\n')
        archive, sha = cef_archive(self.root, layout='split', name='cef-prompt.tar.gz')

        # Answering 'n' declines CEF install.
        tty_no = self.root / 'tty-no'
        tty_no.write_text('n\n')
        xdg_no = self.root / 'xdg-no'
        cef_no = xdg_no / 'romacs/cef'
        run_no = self.run_script(
            env_extra={
                'XDG_DATA_HOME': str(xdg_no),
                'ROMACS_OS_RELEASE': str(os_rel),
                'ROMACS_LDCONFIG': str(ldconfig),
                'ROMACS_CEF_SEARCH_PATH': str(cef_no),
                'ROMACS_CEF_URL': f'file://{archive}',
                'ROMACS_CEF_SHA256': sha,
                'ROMACS_TTY': str(tty_no),
            },
        )
        self.assertEqual(run_no.returncode, 0, run_no.stderr)
        self.assertIn(b'Install CEF runtime for the built-in browser (C-x w)? [Y/n]', run_no.stderr)
        self.assertFalse(cef_no.exists())

        # Empty Enter defaults to yes and installs CEF.
        tty_enter = self.root / 'tty-enter'
        tty_enter.write_text('\n')
        xdg_yes = self.root / 'xdg-yes'
        cef_yes = xdg_yes / 'romacs/cef'
        run_yes = self.run_script(
            env_extra={
                'XDG_DATA_HOME': str(xdg_yes),
                'ROMACS_OS_RELEASE': str(os_rel),
                'ROMACS_LDCONFIG': str(ldconfig),
                'ROMACS_CEF_SEARCH_PATH': str(cef_yes),
                'ROMACS_CEF_URL': f'file://{archive}',
                'ROMACS_CEF_SHA256': sha,
                'ROMACS_TTY': str(tty_enter),
            },
        )
        self.assertEqual(run_yes.returncode, 0, run_yes.stderr)
        self.assertTrue((cef_yes / 'Release/libcef.so').is_file())

    def test_missing_cef_libraries_prompt_warns_on_decline_and_installs_on_yes(self):
        # All core libs present, but missing libnss3.so and libatspi.so.0 for CEF.
        partial_libs = CORE_LIBS + tuple(lib for lib in CEF_LIBS if lib not in ('libnss3.so', 'libatspi.so.0'))
        ldconfig = make_ldconfig_stub(self.root / 'ldconfig-partial', partial_libs)
        os_rel = make_os_release(self.root / 'os-ubuntu', 'ID=ubuntu\nID_LIKE=debian\nPRETTY_NAME="Ubuntu 24.04"\n')
        archive, sha = cef_archive(self.root, layout='split', name='cef-libs.tar.gz')

        # Declining sudo prompt warns but NEVER aborts Romacs install.
        tty_decline = self.root / 'tty-decline'
        tty_decline.write_text('n\n')
        xdg_dec = self.root / 'xdg-dec'
        cef_dec = xdg_dec / 'romacs/cef'
        run_dec = self.run_script(
            '--with-cef',
            env_extra={
                'XDG_DATA_HOME': str(xdg_dec),
                'ROMACS_OS_RELEASE': str(os_rel),
                'ROMACS_LDCONFIG': str(ldconfig),
                'ROMACS_CEF_SEARCH_PATH': str(cef_dec),
                'ROMACS_CEF_URL': f'file://{archive}',
                'ROMACS_CEF_SHA256': sha,
                'ROMACS_TTY': str(tty_decline),
            },
        )
        self.assertEqual(run_dec.returncode, 0, run_dec.stderr)
        self.assertIn(b'libnss3.so', run_dec.stderr)
        self.assertIn(b'libatspi.so.0', run_dec.stderr)
        self.assertIn(b'sudo apt-get update && sudo apt-get install -y libnss3', run_dec.stderr)
        self.assertIn(b'the built-in browser needs those libraries', run_dec.stderr)

        # Accepting sudo prompt executes distro CEF library install via sudo.
        stubs = self.root / 'sudo-stubs'
        stubs.mkdir()
        sudo_log = self.root / 'sudo-calls'
        (stubs / 'sudo').write_text(f'#!/bin/sh\nprintf "%s\\n" "$*" >>"{sudo_log}"\n')
        (stubs / 'sudo').chmod(0o755)
        tty_accept = self.root / 'tty-accept'
        tty_accept.write_text('y\n')
        xdg_acc = self.root / 'xdg-acc'
        cef_acc = xdg_acc / 'romacs/cef'
        run_acc = self.run_script(
            '--with-cef',
            path=f'{stubs}:{self.base_path}',
            env_extra={
                'XDG_DATA_HOME': str(xdg_acc),
                'ROMACS_OS_RELEASE': str(os_rel),
                'ROMACS_LDCONFIG': str(ldconfig),
                'ROMACS_CEF_SEARCH_PATH': str(cef_acc),
                'ROMACS_CEF_URL': f'file://{archive}',
                'ROMACS_CEF_SHA256': sha,
                'ROMACS_TTY': str(tty_accept),
            },
        )
        self.assertEqual(run_acc.returncode, 0, run_acc.stderr)
        calls = sudo_log.read_text().splitlines()
        self.assertEqual(calls[0], 'apt-get update')
        self.assertTrue(calls[1].startswith('env DEBIAN_FRONTEND=noninteractive apt-get install -y libnss3 libnspr4 '))

    def test_arch_cef_offers_pacman_when_in_sync_db(self):
        ldconfig = make_ldconfig_stub(self.root / 'ldconfig-ok', CORE_LIBS + CEF_LIBS)
        os_rel = make_os_release(self.root / 'os-arch', 'ID=arch\nPRETTY_NAME="Arch Linux"\n')
        stubs = self.root / 'arch-stubs'
        stubs.mkdir()
        sudo_log = self.root / 'arch-sudo-calls'
        (stubs / 'pacman').write_text('#!/bin/sh\n[ "$1" = "-Si" ] && [ "$2" = "cef" ] && exit 0\nexit 1\n')
        (stubs / 'pacman').chmod(0o755)
        (stubs / 'sudo').write_text(f'#!/bin/sh\nprintf "%s\\n" "$*" >>"{sudo_log}"\n')
        (stubs / 'sudo').chmod(0o755)
        tty_in = self.root / 'arch-tty'
        tty_in.write_text('y\ny\n')
        run = self.run_script(
            path=f'{stubs}:{self.base_path}',
            env_extra={
                'ROMACS_OS_RELEASE': str(os_rel),
                'ROMACS_LDCONFIG': str(ldconfig),
                'ROMACS_CEF_SEARCH_PATH': str(self.root / 'no-cef'),
                'ROMACS_TTY': str(tty_in),
            },
        )
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(sudo_log.read_text().strip(), 'pacman -S --needed cef')
        self.assertIn(b'CEF runtime installed via pacman', run.stdout)

    def cef_env(self, xdg, archive, sha, **extra):
        """Environment for a user-local CEF install under XDG."""
        ldconfig = make_ldconfig_stub(self.root / 'ldconfig-ok', CORE_LIBS + CEF_LIBS)
        os_rel = make_os_release(self.root / 'os-deb', 'ID=debian\nPRETTY_NAME="Debian 13"\n')
        return {
            'XDG_DATA_HOME': str(xdg),
            'ROMACS_OS_RELEASE': str(os_rel),
            'ROMACS_LDCONFIG': str(ldconfig),
            'ROMACS_CEF_SEARCH_PATH': str(xdg / 'romacs/cef'),
            'ROMACS_CEF_URL': f'file://{archive}',
            'ROMACS_CEF_SHA256': sha,
            **extra,
        }

    def cef_leftovers(self, parent):
        return sorted(p.name for p in parent.glob('.cef-*')) if parent.exists() else []

    def test_a_truncated_cef_archive_publishes_nothing(self):
        archive, sha = truncated_cef_tar(self.root)
        xdg = self.root / 'xdg-trunc'
        run = self.run_script('--with-cef', env_extra=self.cef_env(xdg, archive, sha))
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn(b'CEF was not installed', run.stderr)
        self.assertFalse((xdg / 'romacs/cef').exists())
        self.assertEqual(self.cef_leftovers(xdg / 'romacs'), [])

    def test_replacing_a_cef_dir_never_nests_and_restores_on_failure(self):
        archive, sha = cef_archive(self.root, layout='split', name='cef-replace.tar.gz')
        xdg = self.root / 'xdg-replace'
        cef = xdg / 'romacs/cef'

        def stale():
            cef.mkdir(parents=True, exist_ok=True)
            (cef / 'stale').write_text('old\n')

        # A cef dir reappearing between move-aside and publish (another
        # install) must be replaced, never gain a nested `ready'.
        stubs = self.root / 'mv-recreate'
        stubs.mkdir()
        (stubs / 'mv').write_text(
            '#!/bin/sh\n'
            'command -p mv "$@" || exit\n'
            'src= prev=\n'
            'for arg; do src=$prev; prev=$arg; done\n'
            'case $src in */romacs/cef) mkdir -p "$src" ;; esac\n'
        )
        (stubs / 'mv').chmod(0o755)
        stale()
        run = self.run_script('--with-cef', path=f'{stubs}:{self.base_path}',
                              env_extra=self.cef_env(xdg, archive, sha))
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertFalse((cef / 'ready').exists())
        self.assertFalse((cef / 'stale').exists())
        self.assertTrue((cef / 'Release/libcef.so').is_file())
        self.assertEqual(self.cef_leftovers(xdg / 'romacs'), [])

        # A failed publish puts the old directory back.
        stubs = self.root / 'mv-fail'
        stubs.mkdir()
        (stubs / 'mv').write_text(
            '#!/bin/sh\n'
            'for last; do :; done\n'
            'case $last in */romacs/cef) case $* in *ready*) exit 1 ;; esac ;; esac\n'
            'command -p mv "$@"\n'
        )
        (stubs / 'mv').chmod(0o755)
        for child in cef.iterdir():
            subprocess.run(['rm', '-rf', str(child)], check=True)
        stale()
        run = self.run_script('--with-cef', path=f'{stubs}:{self.base_path}',
                              env_extra=self.cef_env(xdg, archive, sha))
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn(b'CEF was not installed', run.stderr)
        self.assertEqual(sorted(p.name for p in cef.iterdir()), ['stale'])
        self.assertEqual(self.cef_leftovers(xdg / 'romacs'), [])

    def test_arch_yes_passes_noconfirm_to_pacman(self):
        ldconfig = make_ldconfig_stub(self.root / 'ldconfig-none', ())
        os_rel = make_os_release(self.root / 'os-arch', 'ID=arch\nPRETTY_NAME="Arch Linux"\n')
        stubs = self.root / 'arch-yes-stubs'
        stubs.mkdir()
        sudo_log = self.root / 'arch-yes-calls'
        (stubs / 'pacman').write_text('#!/bin/sh\n[ "$1" = "-Si" ] && [ "$2" = "cef" ] && exit 0\nexit 1\n')
        (stubs / 'pacman').chmod(0o755)
        (stubs / 'sudo').write_text(f'#!/bin/sh\nprintf "%s\\n" "$*" >>"{sudo_log}"\n')
        (stubs / 'sudo').chmod(0o755)
        run = self.run_script(
            '--yes',
            path=f'{stubs}:{self.base_path}',
            env_extra={
                'ROMACS_OS_RELEASE': str(os_rel),
                'ROMACS_LDCONFIG': str(ldconfig),
                'ROMACS_CEF_SEARCH_PATH': str(self.root / 'no-cef'),
            },
        )
        self.assertEqual(run.returncode, 0, run.stderr)
        calls = sudo_log.read_text().splitlines()
        self.assertTrue(calls[0].startswith('pacman -S --needed --noconfirm fontconfig '), calls)
        self.assertIn('pacman -S --needed --noconfirm cef', calls)
        self.assertTrue(all('--noconfirm' in call for call in calls if call.startswith('pacman -S')), calls)

    def test_prompts_reach_the_terminal_when_stdout_is_piped(self):
        ldconfig = make_ldconfig_stub(self.root / 'ldconfig-ok', CORE_LIBS + CEF_LIBS)
        xdg = self.root / 'xdg-tee'
        master, slave = pty.openpty()

        def controlling_tty():
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

        environment = {
            'HOME': str(self.home),
            'PATH': self.base_path,
            'TMPDIR': str(self.root),
            'ROMACS_RELEASES': f'file://{self.good}',
            'XDG_DATA_HOME': str(xdg),
            'ROMACS_LDCONFIG': str(ldconfig),
            'ROMACS_CEF_SEARCH_PATH': str(xdg / 'romacs/cef'),
            'ROMACS_CEF_URL': 'file:///nonexistent/should-not-download.tar.gz',
        }
        os.write(master, b'n\n')
        # The script arrives on stdin, as from `curl ... | bash'.
        proc = subprocess.Popen(
            ['bash', '-s', '--'],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            env=environment, cwd=self.root, start_new_session=True,
            pass_fds=(slave,), preexec_fn=controlling_tty,
        )
        os.close(slave)
        out, err = proc.communicate(SCRIPT.read_bytes(), timeout=30)
        terminal = b''
        while select.select([master], [], [], 0.2)[0]:
            try:
                chunk = os.read(master, 4096)
            except OSError:
                break
            if not chunk:
                break
            terminal += chunk
        os.close(master)
        self.assertEqual(proc.returncode, 0, err)
        self.assertIn(b'Install CEF runtime for the built-in browser (C-x w)? [Y/n]', terminal)
        self.assertNotIn(b'non-interactive', out)
        self.assertIn(b'Skipping CEF browser runtime\n', out)
        self.assertNotIn(b'Downloading CEF', out)
        self.assertNotIn(b"couldn't download the CEF runtime", err)
        self.assertFalse((xdg / 'romacs/cef').exists())

    def test_a_relative_xdg_data_home_is_ignored(self):
        archive, sha = cef_archive(self.root, layout='split', name='cef-xdg.tar.gz')
        default_cef = self.home / '.local/share/romacs/cef'
        env = self.cef_env(Path('relative-data'), archive, sha,
                           ROMACS_CEF_SEARCH_PATH=str(default_cef))
        run = self.run_script('--with-cef', env_extra=env)
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertTrue((default_cef / 'Release/libcef.so').is_file())
        self.assertFalse((self.root / 'relative-data').exists())

    def test_uninstall_removes_only_installer_managed_cef(self):
        archive, sha = cef_archive(self.root, layout='split', name='cef-uninstall.tar.gz')
        xdg = self.root / 'xdg-managed'
        cef = xdg / 'romacs/cef'
        env = self.cef_env(xdg, archive, sha)
        self.assertEqual(self.run_script('--with-cef', env_extra=env).returncode, 0)
        self.assertTrue((cef / 'Release/libcef.so').is_file())
        run = self.run_script('--uninstall', env_extra={'XDG_DATA_HOME': str(xdg)})
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertFalse(cef.exists())
        self.assertTrue((xdg / 'romacs').is_dir())

        manual = self.root / 'xdg-manual'
        manual_cef = manual / 'romacs/cef'
        manual_cef.mkdir(parents=True)
        (manual_cef / 'libcef.so').write_bytes(b'lib')
        (manual_cef / 'icudtl.dat').write_bytes(b'icu')
        run = self.run_script('--uninstall', env_extra={'XDG_DATA_HOME': str(manual)})
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertTrue((manual_cef / 'libcef.so').is_file())

    def test_managed_cef_upgrades_when_sha256_changes_and_skips_when_current(self):
        v1_tar, v1_sha = cef_archive(self.root, layout='split', name='cef-v1.tar.gz', payload=b'cef-v1')
        v2_tar, v2_sha = cef_archive(self.root, layout='split', name='cef-v2.tar.gz', payload=b'cef-v2')
        xdg = self.root / 'xdg-upgrade'
        cef = xdg / 'romacs/cef'

        # Initial install writes target SHA-256 into the marker.
        run = self.run_script('--with-cef', env_extra=self.cef_env(xdg, v1_tar, v1_sha))
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual((cef / 'Release/libcef.so').read_bytes(), b'cef-v1')
        self.assertEqual((cef / '.romacs-installer-managed').read_text().strip(), v1_sha)

        # Matching SHA-256 skips re-download even with --with-cef.
        run_same = self.run_script(
            '--with-cef',
            env_extra=self.cef_env(xdg, self.root / 'nonexistent.tar.gz', v1_sha),
        )
        self.assertEqual(run_same.returncode, 0, run_same.stderr)
        self.assertIn(f'CEF runtime found at {cef}'.encode(), run_same.stdout)
        self.assertEqual((cef / 'Release/libcef.so').read_bytes(), b'cef-v1')

        # Non-interactive without --with-cef/--yes keeps existing and notes --with-cef.
        run_nonint = self.run_script(
            env_extra=self.cef_env(xdg, self.root / 'nonexistent.tar.gz', v2_sha),
        )
        self.assertEqual(run_nonint.returncode, 0, run_nonint.stderr)
        self.assertIn(b'pass --with-cef to update', run_nonint.stdout)
        self.assertEqual((cef / 'Release/libcef.so').read_bytes(), b'cef-v1')

        # --no-cef skips update even when newer SHA-256 is available.
        run_skip = self.run_script(
            '--no-cef',
            env_extra=self.cef_env(xdg, self.root / 'nonexistent.tar.gz', v2_sha),
        )
        self.assertEqual(run_skip.returncode, 0, run_skip.stderr)
        self.assertEqual((cef / 'Release/libcef.so').read_bytes(), b'cef-v1')

        # Interactive prompt defaults to yes and respects 'n'.
        tty_no = self.root / 'up-tty-no'
        tty_no.write_text('n\n')
        run_decline = self.run_script(
            env_extra=self.cef_env(xdg, self.root / 'nonexistent.tar.gz', v2_sha, ROMACS_TTY=str(tty_no)),
        )
        self.assertEqual(run_decline.returncode, 0, run_decline.stderr)
        self.assertIn(f'Update CEF runtime at {cef}? [Y/n]'.encode(), run_decline.stderr)
        self.assertEqual((cef / 'Release/libcef.so').read_bytes(), b'cef-v1')

        tty_yes = self.root / 'up-tty-yes'
        tty_yes.write_text('\n')
        run_accept = self.run_script(
            env_extra=self.cef_env(xdg, v2_tar, v2_sha, ROMACS_TTY=str(tty_yes)),
        )
        self.assertEqual(run_accept.returncode, 0, run_accept.stderr)
        self.assertEqual((cef / 'Release/libcef.so').read_bytes(), b'cef-v2')
        self.assertEqual((cef / '.romacs-installer-managed').read_text().strip(), v2_sha)
        self.assertEqual(self.cef_leftovers(xdg / 'romacs'), [])

        # --with-cef atomically upgrades to v1 and updates the marker.
        run_up = self.run_script('--with-cef', env_extra=self.cef_env(xdg, v1_tar, v1_sha))
        self.assertEqual(run_up.returncode, 0, run_up.stderr)
        self.assertEqual((cef / 'Release/libcef.so').read_bytes(), b'cef-v1')
        self.assertEqual((cef / '.romacs-installer-managed').read_text().strip(), v1_sha)
        self.assertEqual(self.cef_leftovers(xdg / 'romacs'), [])

        # Empty marker from an earlier installer release upgrades cleanly too.
        (cef / '.romacs-installer-managed').write_text('')
        run_legacy = self.run_script('--with-cef', env_extra=self.cef_env(xdg, v2_tar, v2_sha))
        self.assertEqual(run_legacy.returncode, 0, run_legacy.stderr)
        self.assertEqual((cef / 'Release/libcef.so').read_bytes(), b'cef-v2')
        self.assertEqual((cef / '.romacs-installer-managed').read_text().strip(), v2_sha)

        # Failed upgrade keeps the existing managed runtime untouched.
        run_bad = self.run_script('--with-cef', env_extra=self.cef_env(xdg, v1_tar, '0' * 64))
        self.assertEqual(run_bad.returncode, 0, run_bad.stderr)
        self.assertIn(b'CEF was not updated; keeping existing runtime', run_bad.stderr)
        self.assertEqual((cef / 'Release/libcef.so').read_bytes(), b'cef-v2')
        self.assertEqual((cef / '.romacs-installer-managed').read_text().strip(), v2_sha)

    def test_hand_installed_cef_is_never_updated(self):
        v2_tar, v2_sha = cef_archive(self.root, layout='split', name='cef-hand.tar.gz', payload=b'cef-v2')
        xdg = self.root / 'xdg-hand'
        cef = xdg / 'romacs/cef'
        cef.mkdir(parents=True)
        (cef / 'libcef.so').write_bytes(b'mine')
        (cef / 'icudtl.dat').write_bytes(b'icu')
        run = self.run_script('--with-cef', env_extra=self.cef_env(xdg, v2_tar, v2_sha))
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual((cef / 'libcef.so').read_bytes(), b'mine')
        self.assertFalse((cef / '.romacs-installer-managed').exists())

    def test_missing_bzip2_offers_install_and_unpacks_bz2(self):
        real_bzip2 = subprocess.run(['sh', '-c', 'command -v bzip2'], capture_output=True, text=True).stdout.strip()
        if not real_bzip2:
            self.skipTest('host has no bzip2')
        bz2_tar, bz2_sha = cef_archive(self.root, layout='split', name='cef-bz2.tar.bz2', mode='w:bz2')
        stubs = self.root / 'bz2-stubs'
        stubs.mkdir()
        sudo_log = self.root / 'bz2-sudo-calls'
        (stubs / 'sudo').write_text(
            f'#!/bin/sh\n'
            f'printf "%s\\n" "$*" >>"{sudo_log}"\n'
            f'case "$*" in *bzip2*) ln -sf "{real_bzip2}" "{stubs}/bzip2" ;; esac\n'
        )
        (stubs / 'sudo').chmod(0o755)
        no_bzip2_path = f'{stubs}{os.pathsep}{path_without(self.root, self.base_path, "bzip2")}'

        # Declining bzip2 install warns with the apt command and leaves Romacs installed.
        tty_no = self.root / 'bz2-tty-no'
        tty_no.write_text('n\n')
        xdg_no = self.root / 'xdg-bz2-no'
        run_no = self.run_script(
            '--with-cef',
            path=no_bzip2_path,
            env_extra=self.cef_env(xdg_no, bz2_tar, bz2_sha, ROMACS_TTY=str(tty_no)),
        )
        self.assertEqual(run_no.returncode, 0, run_no.stderr)
        self.assertIn(b'sudo apt-get update && sudo apt-get install -y bzip2', run_no.stderr)
        self.assertFalse((xdg_no / 'romacs/cef').exists())

        # Accepting installs bzip2 via sudo and unpacks the .tar.bz2 CEF archive.
        tty_yes = self.root / 'bz2-tty-yes'
        tty_yes.write_text('y\n')
        xdg_yes = self.root / 'xdg-bz2-yes'
        run_yes = self.run_script(
            '--with-cef',
            path=no_bzip2_path,
            env_extra=self.cef_env(xdg_yes, bz2_tar, bz2_sha, ROMACS_TTY=str(tty_yes)),
        )
        self.assertEqual(run_yes.returncode, 0, run_yes.stderr)
        self.assertTrue((xdg_yes / 'romacs/cef/Release/libcef.so').is_file())
        calls = sudo_log.read_text().splitlines()
        self.assertEqual(calls, ['apt-get update', 'env DEBIAN_FRONTEND=noninteractive apt-get install -y bzip2'])


    def missing_libs_run(self, os_release_text, *args, path=None, tty=None, **extra):
        """Run with no system library present under OS_RELEASE_TEXT."""
        env = {
            'ROMACS_OS_RELEASE': str(make_os_release(self.root / 'os-release', os_release_text)),
            'ROMACS_LDCONFIG': str(make_ldconfig_stub(self.root / 'ldconfig-empty', ())),
            'ROMACS_CEF_SEARCH_PATH': str(self.root / 'no-cef'),
            **extra,
        }
        if tty is not None:
            (self.root / 'tty').write_text(tty)
            env['ROMACS_TTY'] = str(self.root / 'tty')
        return self.run_script('--no-cef', *args, path=path, env_extra=env)

    def test_derivatives_get_their_parents_package_manager(self):
        arch = 'sudo pacman -S --needed fontconfig freetype2'
        apt = 'sudo apt-get update && sudo apt-get install -y libfontconfig1'
        cases = [
            ('ID=linuxmint\nID_LIKE="ubuntu debian"\n', apt),
            ('ID=linuxmint\nID_LIKE=debian\n', apt),  # LMDE
            ('ID=pop\nID_LIKE="ubuntu debian"\n', apt),
            ('ID=elementary\nID_LIKE=ubuntu\n', apt),
            ('ID=zorin\nID_LIKE="ubuntu debian"\n', apt),
            ('ID=neon\nID_LIKE="ubuntu debian"\n', apt),
            ('ID=kali\nID_LIKE=debian\n', apt),
            ('ID=debian\nPRETTY_NAME="MX Linux"\n', apt),
            ('ID="omarchy"\nID_LIKE="arch"\n', arch),
            ('ID=endeavouros\nID_LIKE=arch\n', arch),
            ('ID=cachyos\nID_LIKE=arch\n', arch),
            ('ID=manjaro\nID_LIKE=arch\n', arch),
            ('ID=garuda\nID_LIKE=arch\n', arch),
            ('ID=steamos\nID_LIKE=arch\n', arch),
        ]
        for text, command in cases:
            with self.subTest(os_release=text):
                run = self.missing_libs_run(text)
                self.assertEqual(run.returncode, 1)
                self.assertIn(command.encode(), run.stderr)

    def test_an_unknown_derivative_falls_back_to_the_package_manager_present(self):
        apt = self.root / 'apt-only'
        stub(apt, 'apt-get', 'exit 0\n')
        pacman = self.root / 'pacman-only'
        stub(pacman, 'pacman', 'exit 0\n')
        without = path_without(self.root, self.base_path, 'pacman', 'apt-get')
        for stubs, command in ((apt, b'apt-get install -y libfontconfig1'),
                               (pacman, b'pacman -S --needed fontconfig')):
            with self.subTest(manager=stubs.name):
                run = self.missing_libs_run('ID=someos\n', path=f'{stubs}{os.pathsep}{without}')
                self.assertEqual(run.returncode, 1)
                self.assertIn(command, run.stderr)

    def test_os_release_falls_back_to_usr_lib(self):
        vendor = make_os_release(self.root / 'usr-lib-os-release', 'ID=debian\nPRETTY_NAME="Debian 13"\n')
        run = self.missing_libs_run(
            '', ROMACS_OS_RELEASE=f'{self.root}/no-such/os-release{os.pathsep}{vendor}')
        self.assertEqual(run.returncode, 1)
        self.assertIn(b'Debian 13', run.stdout)
        self.assertIn(b'apt-get install -y libfontconfig1', run.stderr)

    def test_debian_cef_packages_use_their_t64_names(self):
        # glibc 2.39 admits Ubuntu 24.04+ and Debian 13+, where the plain
        # names (libasound2 ...) are virtual and fail `apt-get install'.
        partial = CORE_LIBS + tuple(lib for lib in CEF_LIBS if lib != 'libasound.so.2')
        os_rel = make_os_release(self.root / 'os-noble', 'ID=ubuntu\nID_LIKE=debian\n')
        cef = self.root / 'cef'
        cef.mkdir()
        (cef / 'libcef.so').write_bytes(b'lib')
        (cef / 'icudtl.dat').write_bytes(b'icu')
        run = self.run_script(env_extra={
            'ROMACS_OS_RELEASE': str(os_rel),
            'ROMACS_LDCONFIG': str(make_ldconfig_stub(self.root / 'ldconfig', partial)),
            'ROMACS_CEF_SEARCH_PATH': str(cef),
        })
        self.assertEqual(run.returncode, 0, run.stderr)
        for package in (b'libasound2t64', b'libcups2t64', b'libatk1.0-0t64',
                        b'libatk-bridge2.0-0t64', b'libatspi2.0-0t64'):
            self.assertIn(package, run.stderr)
        self.assertNotIn(b'libasound2 ', run.stderr)

    def test_glibc_older_than_ubuntu_24_04_refuses_before_any_work(self):
        stubs = self.root / 'glibc'
        for version, code in (('2.35', 1), ('2.36', 1), ('2.39', 0)):
            with self.subTest(glibc=version):
                stub(stubs, 'getconf', f'echo "glibc {version}"\n')
                ok = make_ldconfig_stub(self.root / 'ldconfig-ok', CORE_LIBS + CEF_LIBS)
                run = self.run_script('--no-cef', path=f'{stubs}{os.pathsep}{self.base_path}',
                                      env_extra={'ROMACS_LDCONFIG': str(ok)})
                self.assertEqual(run.returncode, code, run.stderr)
                if code:
                    self.assertIn(f'this system has {version} (Ubuntu 24.04, Debian 13'.encode(), run.stderr)
                    self.assertFalse((self.home / '.local').exists())

    def test_other_architectures_refuse_clearly(self):
        stubs = self.root / 'riscv'
        stub(stubs, 'uname', 'case $1 in -m) echo riscv64 ;; *) echo Linux ;; esac\n')
        run = self.run_script(path=f'{stubs}{os.pathsep}{self.base_path}')
        self.assertEqual(run.returncode, 1)
        self.assertIn(b'releases are x86_64 and aarch64 only; this is riscv64', run.stderr)
        self.assertFalse((self.home / '.local').exists())

    def test_aarch64_installs_and_uninstalls_from_multi_arch_checksums(self):
        stubs = self.root / 'arm64'
        stub(stubs, 'uname', 'case $1 in -m) echo aarch64 ;; *) echo Linux ;; esac\n')
        arm_rel = release(
            self.root / 'arm-rel',
            name='romacs-aarch64-linux',
            extra_checksums=('0' * 64 + '  romacs-x86_64-linux.tar.gz',),
        )
        ok = make_ldconfig_stub(self.root / 'ldconfig-arm', CORE_LIBS + CEF_LIBS)
        path = f'{stubs}{os.pathsep}{self.base_path}'
        env = {'ROMACS_RELEASES': arm_rel.as_uri(), 'ROMACS_LDCONFIG': str(ok)}
        run = self.run_script('--no-cef', path=path, env_extra=env)
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn(b'Platform: aarch64 Linux', run.stdout)
        prefix = self.home / '.local/opt/romacs-aarch64-linux'
        self.assertTrue((prefix / 'bin/romacs').is_file())
        self.assertEqual(os.readlink(self.home / '.local/bin/romacs'), str(prefix / 'bin/romacs'))
        uninstall = self.run_script('--uninstall', path=path, env_extra=env)
        self.assertEqual(uninstall.returncode, 0, uninstall.stderr)
        self.assertFalse(prefix.exists())
        self.assertFalse((self.home / '.local/bin/romacs').exists())

    def test_multi_arch_checksums_missing_host_arch_refuses(self):
        stubs = self.root / 'arm64-missing'
        stub(stubs, 'uname', 'case $1 in -m) echo aarch64 ;; *) echo Linux ;; esac\n')
        arm_rel = release(self.root / 'arm-rel-missing', name='romacs-aarch64-linux')
        (arm_rel / 'latest/download/SHA256SUMS').write_text('0' * 64 + '  romacs-x86_64-linux.tar.gz\n')
        ok = make_ldconfig_stub(self.root / 'ldconfig-arm-missing', CORE_LIBS + CEF_LIBS)
        run = self.run_script(
            '--no-cef',
            path=f'{stubs}{os.pathsep}{self.base_path}',
            env_extra={'ROMACS_RELEASES': arm_rel.as_uri(), 'ROMACS_LDCONFIG': str(ok)},
        )
        self.assertEqual(run.returncode, 1)
        self.assertIn(b"doesn't match its SHA256SUMS", run.stderr)
        self.assertFalse((self.home / '.local/opt/romacs-aarch64-linux').exists())

    def test_uninstall_on_aarch64_leaves_x86_64_install_and_shared_assets_intact(self):
        cef, digest = cef_archive(self.root, layout='split', name='cef-shared.tar.gz')
        ok = make_ldconfig_stub(self.root / 'ldconfig-shared', CORE_LIBS + CEF_LIBS)
        env = {
            'ROMACS_LDCONFIG': str(ok),
            'ROMACS_CEF_URL': cef.as_uri(),
            'ROMACS_CEF_SHA256': digest,
            'ROMACS_CEF_SEARCH_PATH': str(self.home / '.local/share/romacs/cef'),
        }
        # Install on x86_64 (with managed CEF), then run --uninstall on aarch64.
        x64_stubs = self.root / 'x64-stubs'
        stub(x64_stubs, 'uname', 'case $1 in -m) echo x86_64 ;; *) echo Linux ;; esac\n')
        x64_rel = release(self.root / 'x64-rel', name='romacs-x86_64-linux')
        run = self.run_script('--with-cef', path=f'{x64_stubs}{os.pathsep}{self.base_path}',
                              env_extra={**env, 'ROMACS_RELEASES': x64_rel.as_uri()})
        self.assertEqual(run.returncode, 0, run.stderr)
        arm_stubs = self.root / 'arm64-uninstall'
        stub(arm_stubs, 'uname', 'case $1 in -m) echo aarch64 ;; *) echo Linux ;; esac\n')
        un = self.run_script('--uninstall', path=f'{arm_stubs}{os.pathsep}{self.base_path}', env_extra=env)
        self.assertEqual(un.returncode, 0, un.stderr)
        self.assertTrue((self.home / '.local/opt/romacs-x86_64-linux/bin/romacs').is_file())
        self.assertTrue((self.home / '.local/bin/romacs').is_symlink())
        self.assertTrue((self.home / '.local/share/applications/romacs.desktop').is_file())
        self.assertTrue((self.home / '.local/share/icons/hicolor/scalable/apps/romacs.svg').is_file())
        self.assertTrue((self.home / '.local/share/romacs/cef/Release/libcef.so').is_file())

    def test_without_sudo_the_root_command_is_shown_not_offered(self):
        # Stock Debian, installed with a root password, has no sudo.
        run = self.missing_libs_run('ID=debian\n', path=path_without(self.root, self.base_path, 'sudo'), tty='y\n')
        self.assertEqual(run.returncode, 1)
        self.assertNotIn(b'[y/N]', run.stderr)
        self.assertIn(b"""run 'su -c "apt-get update && apt-get install -y libfontconfig1""", run.stderr)

    def test_as_root_packages_install_without_sudo(self):
        stubs = self.root / 'root'
        log = self.root / 'root-calls'
        stub(stubs, 'id', 'echo 0\n')
        stub(stubs, 'apt-get', f'printf "%s\\n" "apt-get $*" >>"{log}"\n')
        stub(stubs, 'sudo', f'echo sudo >>"{log}"; exit 1\n')
        run = self.missing_libs_run('ID=debian\n', path=f'{stubs}{os.pathsep}{self.base_path}', tty='y\n')
        self.assertIn(b"Run 'apt-get update && apt-get install -y libfontconfig1", run.stderr)
        calls = log.read_text().splitlines()
        self.assertEqual(calls[0], 'apt-get update')
        self.assertTrue(calls[1].startswith('apt-get install -y libfontconfig1'), calls)
        self.assertNotIn('sudo', calls)

    def test_a_failed_apt_update_still_installs(self):
        # One broken third-party repository fails `apt-get update'.
        stubs = self.root / 'apt'
        log = self.root / 'apt-calls'
        stub(stubs, 'sudo', f'printf "%s\\n" "$*" >>"{log}"\ncase $1 in apt-get) exit 100 ;; esac\n')
        run = self.missing_libs_run('ID=ubuntu\nID_LIKE=debian\n',
                                    path=f'{stubs}{os.pathsep}{self.base_path}', tty='y\n')
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn(b'apt-get update failed', run.stderr)
        self.assertEqual(len(log.read_text().splitlines()), 2)

    def test_a_refused_sudo_stops_before_apt_get_install(self):
        stubs = self.root / 'sudo-refused'
        log = self.root / 'refused-calls'
        stub(stubs, 'sudo', f'printf "%s\\n" "$*" >>"{log}"\nexit 1\n')
        run = self.missing_libs_run('ID=debian\n', path=f'{stubs}{os.pathsep}{self.base_path}', tty='y\n')
        self.assertEqual(run.returncode, 1)
        self.assertNotIn(b'apt-get update failed', run.stderr)
        self.assertEqual(log.read_text().splitlines(), ['apt-get update'])

    def test_a_failed_pacman_suggests_a_full_upgrade(self):
        stubs = self.root / 'pacman-fail'
        stub(stubs, 'sudo', 'exit 1\n')
        run = self.missing_libs_run('ID=arch\n', path=f'{stubs}{os.pathsep}{self.base_path}', tty='y\n')
        self.assertEqual(run.returncode, 1)
        self.assertIn(b"run 'sudo pacman -Syu' first", run.stderr)
        self.assertFalse((self.home / '.local/opt').exists())

    def test_a_missing_tool_is_named_with_its_package(self):
        stubs = self.root / 'sudo-ok'
        stub(stubs, 'sudo', 'exit 0\n')
        for tool, package in (('curl', 'curl'), ('tar', 'tar'), ('gzip', 'gzip'),
                              ('sha256sum', 'coreutils'), ('mktemp', 'coreutils'),
                              ('flock', 'util-linux')):
            with self.subTest(tool=tool):
                path = f'{stubs}{os.pathsep}{path_without(self.root, self.base_path, tool)}'
                run = self.missing_libs_run('ID=debian\n', path=path)
                self.assertEqual(run.returncode, 1)
                self.assertIn(f'the installer needs {tool},'.encode(), run.stderr)
                self.assertIn(f"run 'sudo apt-get update && sudo apt-get install -y {package}'".encode(),
                              run.stderr)
                self.assertFalse((self.home / '.local').exists())

    def test_a_failed_download_names_the_url(self):
        run = self.run_script('--no-compile', releases=self.root / 'nowhere')
        self.assertEqual(run.returncode, 1)
        self.assertIn(b"couldn't download file://", run.stderr)
        self.assertFalse((self.home / '.local/opt').exists() and any((self.home / '.local/opt').iterdir()))

    def test_ctrl_c_between_the_moves_keeps_the_old_installation(self):
        self.run_script('--no-compile')
        (self.prefix / 'kept').write_text('still here\n')
        # Interrupt right after the old tree has moved aside, before the
        # new one takes its place.
        stubs = self.root / 'interrupt'
        stub(stubs, 'mv', '/usr/bin/mv "$@" || exit\n'
                          'case $* in *.romacs-new*/old) kill -INT $PPID ;; esac\n')
        run = self.run_script('--no-compile', path=f'{stubs}{os.pathsep}{self.base_path}')
        self.assertEqual(run.returncode, 130, run.stderr)
        self.assertIn(b'interrupted', run.stderr)
        self.assertTrue((self.prefix / 'kept').exists())
        self.assertEqual(sorted(p.name for p in self.prefix.parent.iterdir()), [NAME])
        self.assertEqual((self.home / '.local/bin/romacs').resolve(), self.prefix / 'bin/romacs')

    def test_the_launch_line_and_path_advice_follow_path(self):
        ok = make_ldconfig_stub(self.root / 'ldconfig-ok', CORE_LIBS + CEF_LIBS)
        env = {'ROMACS_LDCONFIG': str(ok), 'SHELL': '/usr/bin/zsh'}
        off_path = self.run_script('--no-cef', env_extra=env)
        self.assertEqual(off_path.returncode, 0, off_path.stderr)
        self.assertIn(b"~/.local/bin isn't on your PATH", off_path.stderr)
        self.assertIn(b""">> ~/.zshrc""", off_path.stderr)
        self.assertIn(b'    ~/.local/bin/romacs\n', off_path.stdout)

        on_path = self.run_script('--no-cef', path=f'{self.home}/.local/bin{os.pathsep}{self.base_path}',
                                  env_extra=env)
        self.assertEqual(on_path.returncode, 0, on_path.stderr)
        self.assertNotIn(b'PATH', on_path.stderr)
        self.assertIn(b'    romacs\n', on_path.stdout)

    def test_uninstall_with_nothing_installed_says_so(self):
        run = self.run_script('--uninstall')
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn(b'nothing to remove', run.stdout)
        self.assertEqual([p.name for p in (self.home / '.local').iterdir()], ['.romacs-install.lock'])

    def installed_state(self):
        """The release tree's marker, the launcher's target and the desktop
        entry and icon, as an earlier install left them."""
        local = self.home / '.local'
        return (
            (self.prefix / 'kept').read_text() if (self.prefix / 'kept').exists() else None,
            os.readlink(local / 'bin/romacs') if (local / 'bin/romacs').is_symlink() else None,
            (local / 'share/applications/romacs.desktop').read_text()
            if (local / 'share/applications/romacs.desktop').exists() else None,
            (local / 'share/icons/hicolor/scalable/apps/romacs.svg').read_bytes()
            if (local / 'share/icons/hicolor/scalable/apps/romacs.svg').exists() else None,
        )

    def test_a_failure_after_placing_rolls_everything_back(self):
        self.assertEqual(self.run_script('--no-compile').returncode, 0)
        (self.prefix / 'kept').write_text('still here\n')
        desktop = self.home / '.local/share/applications/romacs.desktop'
        desktop.write_text(desktop.read_text() + '# the earlier entry\n')
        (self.home / '.local/share/icons/hicolor/scalable/apps/romacs.svg').write_bytes(b'<svg>earlier</svg>')
        before = self.installed_state()
        # The new release is in place; its launcher link fails.
        stubs = self.root / 'ln-fails'
        stub(stubs, 'ln', 'exit 1\n')
        run = self.run_script('--no-compile', path=f'{stubs}{os.pathsep}{self.base_path}')
        self.assertEqual(run.returncode, 1, run.stderr)
        self.assertIn(b'rolled back; the earlier installation is as it was', run.stderr)
        self.assertEqual(self.installed_state(), before)
        self.assertEqual(sorted(p.name for p in self.prefix.parent.iterdir()), [NAME])

    def test_ctrl_c_during_desktop_registration_rolls_back(self):
        stubs = self.root / 'udd-interrupt'
        stub(stubs, 'update-desktop-database', 'kill -INT $PPID\n')
        path = f'{stubs}{os.pathsep}{self.base_path}'
        # A first install leaves nothing behind.
        run = self.run_script('--no-compile', path=path)
        self.assertEqual(run.returncode, 130, run.stderr)
        self.assertIn(b'rolled back; nothing was installed', run.stderr)
        self.assertEqual(self.installed_state(), (None, None, None, None))
        for program in ('romacs-mcp', 'romacs-relay'):
            self.assertFalse((self.home / '.local/bin' / program).is_symlink())
        self.assertEqual(list(self.prefix.parent.iterdir()), [])
        # An upgrade leaves the earlier one as it was.
        self.assertEqual(self.run_script('--no-compile').returncode, 0)
        (self.prefix / 'kept').write_text('still here\n')
        desktop = self.home / '.local/share/applications/romacs.desktop'
        desktop.write_text('# the earlier entry\n')
        (self.home / '.local/share/icons/hicolor/scalable/apps/romacs.svg').write_bytes(b'<svg>earlier</svg>')
        before = self.installed_state()
        self.assertEqual(before[3], b'<svg>earlier</svg>')
        run = self.run_script('--no-compile', path=path)
        self.assertEqual(run.returncode, 130, run.stderr)
        self.assertEqual(self.installed_state(), before)
        self.assertEqual(sorted(p.name for p in self.prefix.parent.iterdir()), [NAME])

    def test_an_earlier_release_that_cannot_go_back_is_kept_and_named(self):
        self.assertEqual(self.run_script('--no-compile').returncode, 0)
        (self.prefix / 'kept').write_text('still here\n')
        stubs = self.root / 'restore-fails'
        stub(stubs, 'ln', 'exit 1\n')
        stub(stubs, 'mv', 'for a; do last=$a; done\n'
                          'case $* in *.romacs-new*/old*) [ "$last" = "${last%/old}" ] && exit 1 ;; esac\n'
                          'exec /usr/bin/mv "$@"\n')
        run = self.run_script('--no-compile', path=f'{stubs}{os.pathsep}{self.base_path}')
        self.assertEqual(run.returncode, 1, run.stderr)
        kept = [p for p in self.prefix.parent.glob('.romacs-new.*/old')]
        self.assertEqual(len(kept), 1, run.stderr)
        self.assertEqual((kept[0] / 'kept').read_text(), 'still here\n')
        self.assertIn(b"couldn't roll the install back fully", run.stderr)
        self.assertIn(f'the earlier installation is at {kept[0]}'.encode(), run.stderr)

    def hold_install_lock(self):
        """Take the installers' lock as a running install would; return its fd."""
        (self.home / '.local').mkdir(parents=True, exist_ok=True)
        held = os.open(self.home / '.local/.romacs-install.lock', os.O_WRONLY | os.O_CREAT | os.O_APPEND)
        fcntl.flock(held, fcntl.LOCK_EX)
        return held

    def start_waiting(self, *args):
        """Start the installer with ARGS and return it once it waits for the lock."""
        environment = {'HOME': str(self.home), 'PATH': self.base_path, 'TMPDIR': str(self.root),
                       'ROMACS_RELEASES': f'file://{self.good}'}
        proc = subprocess.Popen(['bash', str(SCRIPT), *args], stdin=subprocess.DEVNULL,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=environment,
                                cwd=self.root, start_new_session=True)
        for line in proc.stdout:
            if b'Waiting for another Romacs install to finish' in line:
                return proc
        proc.wait(timeout=30)
        self.fail(f'the installer did not wait: {proc.stderr.read()!r}')

    def test_an_uninstall_waits_for_an_install_that_has_not_made_opt_yet(self):
        held = self.hold_install_lock()
        try:
            proc = self.start_waiting('--uninstall')
            # The install holding the lock places its release meanwhile.
            self.assertFalse((self.home / '.local/opt').exists())
            (self.prefix / 'bin').mkdir(parents=True)
            (self.home / '.local/bin').mkdir(parents=True)
            (self.home / '.local/bin/romacs').symlink_to(self.prefix / 'bin/romacs')
        finally:
            fcntl.flock(held, fcntl.LOCK_UN)
            os.close(held)
        out = proc.stdout.read()
        self.assertEqual(proc.wait(timeout=30), 0, proc.stderr.read())
        self.assertIn(b'Removed Romacs', out)
        self.assertFalse(self.prefix.exists())
        self.assertFalse((self.home / '.local/bin/romacs').is_symlink())

    def test_a_second_install_waits_for_the_first(self):
        opt = self.home / '.local/opt'
        held = self.hold_install_lock()
        try:
            proc = self.start_waiting('--no-compile')
            self.assertFalse(self.prefix.exists())
            self.assertFalse(opt.exists() and any(opt.glob('.romacs-new.*')))
        finally:
            fcntl.flock(held, fcntl.LOCK_UN)
            os.close(held)
        proc.stdout.read()
        self.assertEqual(proc.wait(timeout=30), 0, proc.stderr.read())
        self.assertTrue((self.prefix / 'bin/romacs').is_file())

    def test_rollback_never_writes_through_a_symlinked_entry_or_icon(self):
        self.assertEqual(self.run_script('--no-compile').returncode, 0)
        local = self.home / '.local/share'
        dotfiles = self.home / 'dotfiles'
        dotfiles.mkdir()
        (dotfiles / 'romacs.desktop').write_text('# my own entry\n')
        (dotfiles / 'romacs.svg').write_bytes(b'<svg>mine</svg>')
        links = {local / 'applications/romacs.desktop': dotfiles / 'romacs.desktop',
                 local / 'icons/hicolor/scalable/apps/romacs.svg': dotfiles / 'romacs.svg'}
        for link, target in links.items():
            link.unlink()
            link.symlink_to(target)
        stubs = self.root / 'udd-interrupt'
        stub(stubs, 'update-desktop-database', 'kill -INT $PPID\n')
        run = self.run_script('--no-compile', path=f'{stubs}{os.pathsep}{self.base_path}')
        self.assertEqual(run.returncode, 130, run.stderr)
        self.assertEqual((dotfiles / 'romacs.desktop').read_text(), '# my own entry\n')
        self.assertEqual((dotfiles / 'romacs.svg').read_bytes(), b'<svg>mine</svg>')
        for link, target in links.items():
            self.assertEqual(os.readlink(link), str(target))
        self.assertEqual(sorted(p.name for p in local.rglob('.romacs-install.*')), [])

    def test_a_pacman_interrupted_installing_cef_ends_the_install(self):
        ok = make_ldconfig_stub(self.root / 'ldconfig-ok', CORE_LIBS + CEF_LIBS)
        stubs = self.root / 'pacman-130'
        log = self.root / 'cef-downloads'
        stub(stubs, 'pacman', '[ "$1" = -Si ] && exit 0\nexit 1\n')
        stub(stubs, 'sudo', 'case $* in "pacman -S"*) exit 130 ;; esac\nexit 1\n')
        stub(stubs, 'curl', f'case $* in *spotifycdn*) echo "$*" >>"{log}"; exit 1 ;; esac\n'
                            f'exec {shutil.which("curl")} "$@"\n')
        (self.root / 'tty').write_text('y\ny\n')
        run = self.run_script(path=f'{stubs}{os.pathsep}{self.base_path}', env_extra={
            'ROMACS_OS_RELEASE': str(make_os_release(self.root / 'os-arch', 'ID=arch\n')),
            'ROMACS_LDCONFIG': str(ok),
            'ROMACS_CEF_SEARCH_PATH': str(self.root / 'no-cef'),
            'ROMACS_TTY': str(self.root / 'tty'),
        })
        self.assertEqual(run.returncode, 130, run.stderr)
        self.assertIn(b'interrupted', run.stderr)
        self.assertFalse(log.exists(), 'the installer went on to download CEF')
        self.assertNotIn(b'falling back', run.stderr)

    def test_the_desktop_entry_quotes_any_home(self):
        self.home = self.root / 'a |&$`\\" home'
        self.home.mkdir()
        self.prefix = self.home / '.local/opt' / NAME
        run = self.run_script('--no-compile')
        self.assertEqual(run.returncode, 0, run.stderr)
        launcher = f'{self.home}/.local/bin/romacs'
        entry = (self.home / '.local/share/applications/romacs.desktop').read_text()
        # Inside the quotes " ` $ \ take a backslash, and the string value
        # doubles every backslash.
        quoted = (launcher.replace('\\', '\\\\').replace('"', '\\"')
                  .replace('`', '\\`').replace('$', '\\$').replace('\\', '\\\\'))
        self.assertEqual(entry, f'Exec="{quoted}" %F\n')
        self.assertEqual(entry, f'Exec="{self.root}/a |&\\\\$\\\\`\\\\\\\\\\\\" home/.local/bin/romacs" %F\n')

    def test_glib_reads_the_exec_back_as_the_launcher_for_any_home(self):
        try:
            from gi.repository import GLib
        except ImportError:
            self.skipTest('no GLib (python3-gi) to parse the desktop entry')
        self.home = self.root / 'a\nb\rc\td |&$`\\"% home'
        self.home.mkdir()
        self.prefix = self.home / '.local/opt' / NAME
        run = self.run_script('--no-compile')
        self.assertEqual(run.returncode, 0, run.stderr)
        entry = (self.home / '.local/share/applications/romacs.desktop').read_text()
        self.assertEqual(entry.count('\n'), 1, entry)
        full = self.root / 'full.desktop'
        full.write_text(f'[Desktop Entry]\nType=Application\nName=Romacs\n{entry}')
        if shutil.which('desktop-file-validate'):
            check = subprocess.run(['desktop-file-validate', str(full)], capture_output=True)
            self.assertEqual(check.returncode, 0, check.stdout + check.stderr)
        keys = GLib.KeyFile()
        keys.load_from_file(str(full), GLib.KeyFileFlags.NONE)
        _, argv = GLib.shell_parse_argv(keys.get_string('Desktop Entry', 'Exec'))
        # Field codes expand after parsing, %% to % (GLib's
        # expand_application_parameters).
        self.assertEqual(argv[0].replace('%%', '%'), f'{self.home}/.local/bin/romacs')
        self.assertEqual(argv[1:], ['%F'])

    def test_files_beside_the_entry_and_icon_are_not_the_installers(self):
        share = self.home / '.local/share'
        mine = {share / 'applications/romacs.desktop.romacs-new': b'# my desktop draft\n',
                share / 'icons/hicolor/scalable/apps/romacs.svg.romacs-new': b'<svg>my draft</svg>'}
        for path, data in mine.items():
            path.parent.mkdir(parents=True)
            path.write_bytes(data)
        # A verified archive with no bin/romacs fails inside the placement.
        empty = self.root / 'empty'
        (empty / 'tree' / NAME).mkdir(parents=True)
        out = empty / 'latest/download'
        out.mkdir(parents=True)
        with tarfile.open(out / f'{NAME}.tar.gz', 'w:gz') as tar:
            tar.add(empty / 'tree' / NAME, arcname=NAME)
        digest = hashlib.sha256((out / f'{NAME}.tar.gz').read_bytes()).hexdigest()
        (out / 'SHA256SUMS').write_text(f'{digest}  {NAME}.tar.gz\n')
        failed = self.run_script('--no-compile', releases=empty)
        self.assertEqual(failed.returncode, 1, failed.stderr)
        self.assertIn(b'holds no bin/romacs', failed.stderr)
        installed = self.run_script('--no-compile')
        self.assertEqual(installed.returncode, 0, installed.stderr)
        for path, data in mine.items():
            self.assertEqual(path.read_bytes(), data)
        self.assertEqual(sorted(p.name for p in share.rglob('.romacs-install.*')), [])
        self.assertEqual(oct((share / 'applications/romacs.desktop').stat().st_mode & 0o777), '0o644')
        self.assertEqual(oct((share / 'icons/hicolor/scalable/apps/romacs.svg').stat().st_mode & 0o777), '0o644')


MAC_NAME = 'romacs-aarch64-macos'
MAC_PROGRAMS = ('romacs', 'romacs-vm-gui', 'romacs-keeper', 'romacs-mcp',
                'romacs-agent-host', 'romacs-mail', 'romacs-remote', 'romacs-relay')
# What ~/.local/bin links, as on Linux: the launcher and the companions.
MAC_LINKED = ('romacs', 'romacs-mcp', 'romacs-relay')


def mac_release(root, damaged=False):
    """Write a macOS release, Romacs.app with stub programs, under
    ROOT/latest/download and return ROOT."""
    app = root / 'tree' / MAC_NAME / 'Romacs.app/Contents'
    (app / 'MacOS').mkdir(parents=True)
    (app / 'Resources/bin').mkdir(parents=True)
    for program in MAC_PROGRAMS:
        (app / 'Resources/bin' / program).write_text(STUB)
        (app / 'Resources/bin' / program).chmod(0o755)
    out = root / 'latest/download'
    out.mkdir(parents=True)
    archive = out / f'{MAC_NAME}.tar.gz'
    with tarfile.open(archive, 'w:gz') as tar:
        tar.add(root / 'tree' / MAC_NAME, arcname=MAC_NAME)
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    (out / 'SHA256SUMS').write_text(f'{digest}  {MAC_NAME}.tar.gz\n')
    if damaged:
        archive.write_bytes(archive.read_bytes()[:64])
    return root


MAC_FRAMEWORK = 'Chromium Embedded Framework.framework'


def mac_cef_archive(root, name, layout='distribution', payload=b'fake-framework'):
    """A stand-in for CEF's macOS minimal build, the framework in a
    distribution's Release/ beside its headers and license, or alone at
    the top: return (path, sha256)."""
    top = root / f'cef-src-{name}' / 'cef_binary_158.0.7_macosarm64_minimal'
    framework = top / 'Release' / MAC_FRAMEWORK if layout == 'distribution' else top / MAC_FRAMEWORK
    (framework / 'Resources').mkdir(parents=True)
    (framework / 'Chromium Embedded Framework').write_bytes(payload)
    (framework / 'Resources/icudtl.dat').write_bytes(b'icu')
    if layout == 'distribution':
        (top / 'include').mkdir()
        (top / 'include/cef_version.h').write_text('/* headers */\n')
        (top / 'LICENSE.txt').write_text('license\n')
    archive = root / name
    with tarfile.open(archive, 'w:gz') as tar:
        tar.add(top, arcname=top.name)
    return archive, hashlib.sha256(archive.read_bytes()).hexdigest()


@unittest.skipUnless(platform.system() == 'Darwin' and platform.machine() == 'arm64',
                     'the macOS installer runs on Apple silicon')
class MacInstallTests(unittest.TestCase):
    """The installer on a Mac, run by macOS's own bash 3.2."""

    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.home = self.root / 'my home'
        self.home.mkdir()
        self.app = self.home / 'Applications/Romacs.app'
        self.bin = self.home / '.local/bin'
        # Where the installer puts CEF, and the session looks for it
        # (romacs-browser-cef-path).
        self.cef = self.home / '.local/share/romacs/cef'
        self.good = mac_release(self.root / 'good')
        # Homebrew's libraries, as the app links them.
        self.brew = self.root / 'brew-opt'
        for library in ('fontconfig/lib/libfontconfig.1.dylib', 'freetype/lib/libfreetype.6.dylib'):
            (self.brew / library).parent.mkdir(parents=True)
            (self.brew / library).write_bytes(b'')

    def run_script(self, *args, releases=None, env_extra=None):
        environment = {
            'HOME': str(self.home),
            'PATH': '/usr/bin:/bin:/usr/sbin:/sbin',
            'TMPDIR': str(self.root),
            'ROMACS_RELEASES': f'file://{releases or self.good}',
            'ROMACS_HOMEBREW_OPT': str(self.brew),
        }
        environment.update(env_extra or {})
        return subprocess.run(['/bin/bash', '-s', '--', *args], input=SCRIPT.read_bytes(), env=environment,
                              capture_output=True, cwd=self.root, start_new_session=True)

    def test_installs_the_app_and_links_its_programs(self):
        for attempt in ('install', 'again'):
            with self.subTest(attempt=attempt):
                run = self.run_script()
                self.assertEqual(run.returncode, 0, run.stderr)
                self.assertIn(b'Installed to ~/Applications/Romacs.app', run.stdout)
                self.assertIn(b'Skipping CEF browser runtime (non-interactive; pass --with-cef to install)', run.stdout)
                self.assertFalse(self.cef.exists())
                for program in MAC_LINKED:
                    link = self.bin / program
                    self.assertEqual(os.readlink(link), f'{self.app}/Contents/Resources/bin/{program}')
                self.assertEqual(sorted(p.name for p in self.bin.iterdir()), sorted(MAC_LINKED))
                self.assertEqual(sorted(p.name for p in self.app.parent.iterdir()), ['Romacs.app'])
        subprocess.run([self.bin / 'romacs', '-Q'], env={'HOME': str(self.home)}, check=True)
        self.assertEqual((self.home / 'romacs-calls').read_text(), '-Q\n')

    def test_a_damaged_download_changes_nothing(self):
        run = self.run_script(releases=mac_release(self.root / 'bad', damaged=True))
        self.assertEqual(run.returncode, 1)
        self.assertIn(b"doesn't match its SHA256SUMS", run.stderr)
        self.assertFalse(self.app.exists())
        self.assertFalse(self.bin.exists())

    def test_an_app_or_link_not_its_own_is_left_alone(self):
        (self.app / 'Contents').mkdir(parents=True)
        run = self.run_script()
        self.assertEqual(run.returncode, 1)
        self.assertIn(b"Romacs.app already exists and isn't this installer's", run.stderr)
        removal = self.run_script('--uninstall')
        self.assertEqual(removal.returncode, 0, removal.stderr)
        self.assertTrue((self.app / 'Contents').is_dir())
        shutil.rmtree(self.app)
        self.bin.mkdir(parents=True)
        (self.bin / 'romacs-mcp').symlink_to('/usr/bin/true')
        run = self.run_script()
        self.assertEqual(run.returncode, 1)
        self.assertIn(b"romacs-mcp already exists and isn't this installer's", run.stderr)
        self.assertFalse(self.app.exists())

    def test_uninstall_removes_only_what_it_placed(self):
        self.assertEqual(self.run_script().returncode, 0)
        (self.bin / 'mine').write_text('keep\n')
        config = self.home / '.config/romacs/init.el'
        config.parent.mkdir(parents=True)
        config.write_text(';; mine\n')
        run = self.run_script('--uninstall')
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertFalse(self.app.exists())
        self.assertEqual(sorted(p.name for p in self.bin.iterdir()), ['mine'])
        self.assertEqual(config.read_text(), ';; mine\n')
        again = self.run_script('--uninstall')
        self.assertIn(b"isn't installed in ~/Applications", again.stdout)

    def cef_env(self, archive, sha256):
        return {'ROMACS_CEF_URL': f'file://{archive}', 'ROMACS_CEF_SHA256': sha256}

    def test_with_cef_installs_the_framework_and_updates_it(self):
        archive, sha = mac_cef_archive(self.root, 'cef.tar.gz')
        run = self.run_script('--with-cef', env_extra=self.cef_env(archive, sha))
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn(b'CEF runtime installed at ~/.local/share/romacs/cef', run.stdout)
        self.assertEqual(sorted(p.name for p in self.cef.iterdir()),
                         ['.romacs-installer-managed', MAC_FRAMEWORK, 'LICENSE.txt'])
        self.assertEqual((self.cef / MAC_FRAMEWORK / 'Chromium Embedded Framework').read_bytes(), b'fake-framework')
        self.assertEqual((self.cef / '.romacs-installer-managed').read_text().strip(), sha)
        self.assertEqual(sorted(p.name for p in self.cef.parent.iterdir()), ['cef'])
        # Found where the session looks: not fetched again.
        again = self.run_script('--with-cef', env_extra=self.cef_env(self.root / 'absent.tar.gz', sha))
        self.assertEqual(again.returncode, 0, again.stderr)
        self.assertIn(f'CEF runtime found at {self.cef}'.encode(), again.stdout)
        # Another pinned archive replaces the one this installer placed.
        newer, newer_sha = mac_cef_archive(self.root, 'newer.tar.gz', layout='flat', payload=b'newer')
        update = self.run_script('--with-cef', env_extra=self.cef_env(newer, newer_sha))
        self.assertEqual(update.returncode, 0, update.stderr)
        self.assertIn(b'update available', update.stdout)
        self.assertEqual((self.cef / MAC_FRAMEWORK / 'Chromium Embedded Framework').read_bytes(), b'newer')
        self.assertEqual((self.cef / '.romacs-installer-managed').read_text().strip(), newer_sha)
        self.assertEqual(sorted(p.name for p in self.cef.parent.iterdir()), ['cef'])

    def test_yes_installs_cef_unless_no_cef(self):
        archive, sha = mac_cef_archive(self.root, 'cef.tar.gz')
        skipped = self.run_script('--yes', '--no-cef', env_extra=self.cef_env(archive, sha))
        self.assertEqual(skipped.returncode, 0, skipped.stderr)
        self.assertIn(b'Skipping CEF browser runtime (--no-cef)', skipped.stdout)
        self.assertFalse(self.cef.exists())
        run = self.run_script('--yes', env_extra=self.cef_env(archive, sha))
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertTrue((self.cef / MAC_FRAMEWORK / 'Resources/icudtl.dat').is_file())

    def test_a_cef_download_that_does_not_match_is_not_placed(self):
        archive, _ = mac_cef_archive(self.root, 'cef.tar.gz')
        run = self.run_script('--with-cef', env_extra=self.cef_env(archive, '0' * 64))
        # CEF is optional: Romacs stays installed, and no runtime is placed.
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn(b"the CEF download doesn't match its SHA-256", run.stderr)
        self.assertIn(b'CEF was not installed', run.stderr)
        self.assertTrue(self.app.is_dir())
        self.assertFalse(self.cef.exists())

    def test_an_archive_without_the_framework_is_refused(self):
        top = self.root / 'not-cef/cef_binary_linux64_minimal'
        (top / 'Release').mkdir(parents=True)
        (top / 'Release/libcef.so').write_bytes(b'lib')
        archive = self.root / 'linux.tar.gz'
        with tarfile.open(archive, 'w:gz') as tar:
            tar.add(top, arcname=top.name)
        sha = hashlib.sha256(archive.read_bytes()).hexdigest()
        run = self.run_script('--with-cef', env_extra=self.cef_env(archive, sha))
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn(f'holds no valid runtime ({MAC_FRAMEWORK})'.encode(), run.stderr)
        self.assertFalse(self.cef.exists())
        self.assertEqual(list(self.cef.parent.iterdir()), [])

    def test_uninstall_removes_only_the_cef_it_placed(self):
        archive, sha = mac_cef_archive(self.root, 'cef.tar.gz')
        self.assertEqual(self.run_script('--with-cef', env_extra=self.cef_env(archive, sha)).returncode, 0)
        run = self.run_script('--uninstall')
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertFalse(self.cef.exists())
        self.assertFalse(self.app.exists())
        # A runtime the person put there has no marker, and stays.
        (self.cef / MAC_FRAMEWORK / 'Resources').mkdir(parents=True)
        (self.cef / MAC_FRAMEWORK / 'Resources/icudtl.dat').write_bytes(b'mine')
        self.assertEqual(self.run_script().returncode, 0)
        again = self.run_script('--uninstall')
        self.assertEqual(again.returncode, 0, again.stderr)
        self.assertFalse(self.app.exists())
        self.assertEqual((self.cef / MAC_FRAMEWORK / 'Resources/icudtl.dat').read_bytes(), b'mine')

    def test_missing_homebrew_libraries_are_asked_for(self):
        shutil.rmtree(self.brew / 'freetype')
        answer = self.root / 'answer'
        answer.write_text('n\n')
        run = self.run_script(env_extra={'ROMACS_TTY': str(answer)})
        self.assertEqual(run.returncode, 1)
        self.assertIn(b"Romacs needs Homebrew's freetype", run.stderr)
        self.assertIn(b"run 'brew install freetype', then run this again", run.stderr)
        self.assertFalse(self.app.exists())

    def test_a_second_install_waits_for_the_first(self):
        lock = self.home / '.local/.romacs-install.lock'
        lock.parent.mkdir(parents=True)
        with open(lock, 'a') as held:
            fcntl.flock(held, fcntl.LOCK_EX)
            waiting = subprocess.Popen(['/bin/bash', '-s'], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                       stderr=subprocess.PIPE, cwd=self.root, start_new_session=True,
                                       env={'HOME': str(self.home), 'PATH': '/usr/bin:/bin:/usr/sbin:/sbin',
                                            'TMPDIR': str(self.root), 'ROMACS_RELEASES': f'file://{self.good}',
                                            'ROMACS_HOMEBREW_OPT': str(self.brew)})
            waiting.stdin.write(SCRIPT.read_bytes())
            waiting.stdin.close()
            time.sleep(3)
            self.assertIsNone(waiting.poll())
            self.assertFalse(self.app.exists())
        out, err = waiting.communicate(timeout=60)
        self.assertEqual(waiting.returncode, 0, err)
        self.assertIn(b'Waiting for another Romacs install', out)
        self.assertTrue(self.app.is_dir())


if __name__ == '__main__':
    unittest.main()

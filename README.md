<!-- perfbench-lead-begin -->
# Romacs

![One Romacs frame: an embedded CEF browser beside the GPU-rendered *Romacs* landing screen](assets/readme/romacs-intro.webp)

A Lisp machine in Rust with a Smalltalk-style live image: isolated worker VMs,
decoupled GPU rendering, direct C FFI, and native agent orchestration.  Ready
out of the box — tree-sitter, fuzzy completion, embedded terminal, PDF reader,
themes, and agents work on first launch.

- **Live image.**  World snapshots, atomic session images, and live Lisp
  updates carry buffers, windows, histories, and running sessions across
  supervised restarts — closer to a Pharo image than a cold-boot text editor.
- **Isolated worker VMs.**  Message-passing isolates run parses, searches,
  syncs, and background loads over frozen snapshots off the main VM.
- **Composable syntax engine.**  Monoidal rope syntax summaries skip untouched
  text on edits; tree-sitter queries compile and match natively in Rust.
- **Direct C FFI.**  Call any shared library straight from Lisp via `libffi`,
  with no C glue required.
- **Decoupled GPU display & agents.**  Immutable frame snapshots hand off to a
  dedicated `wgpu` render thread; Claude, Codex, and multi-agent sessions live
  inside the machine with every buffer, window, and process open to Lisp and
  MCP.
- **Emacs Lisp runtime.**  Programmable top to bottom in Emacs Lisp and held to
  the GNU test suite — existing packages and init files carry over if you have
  them.

Yes, [Doom runs in a Romacs buffer](https://github.com/romacs-org/romacs-doom).
The game runs in a separate C process, with one Emacs Lisp file connecting
it to Romacs through the [external surface protocol](doc/external-surfaces.org).

For a full overview of Romacs's design and repository layout, see
[ARCHITECTURE.md](ARCHITECTURE.md).

## Comparison with similar programs

### GNU Emacs

The OG Emacs.  Romacs brings ~15× faster key input, 100×+ faster syntax
parsing, GPU rendering, isolated worker VMs, and a complete out-of-the-box
setup.  It also gives you real freedom to modify the machine as you wish:
direct `libffi` binds any shared library or external program straight from
Lisp, with no module gatekeeping deciding what software you are allowed to run.

| | Romacs | GNU Emacs | |
| --- | ---: | ---: | ---: |
| Syntax parse a 40K-line C file (10 edits) | **594 µs** | 108 ms | **181×** |
| Open a 15 MB C header, UI freeze | **12.8 ms** | 1.84 s | **144×** |
| Fuzzy file-find across 5,000 files (`C-x C-f`) | **2.51 ms** | 88.2 ms | **35×** |
| Type a key in a 40K-line C file | **1.04 ms** | 15.4 ms | **15×** |
| Fontify a 40K-line C file | **303 ms** | 831 ms | **2.7×** |
| Open a 15 MB C header | **12.9 ms** | 1.9 s | **147×** |
| Open a 40K-line C file | **23 ms** | 423 ms | **18×** |

Full results, losses included: [doc/benchmarks.md](doc/benchmarks.md).
<!-- perfbench-lead-end -->

#### TRAMP

Romacs replaces GNU TRAMP's shell-scraping Elisp with a multiplexed binary RPC
daemon (`romacs-remote`) over direct Tailscale WireGuard TCP, SSH, or
containers, with `inotify`-invalidated caching and a zero-setup Python 3
fallback.  Measured against GNU TRAMP on a 1 ms LAN Tailscale host and a 121 ms
WAN host:

| | Romacs | GNU TRAMP | |
| --- | ---: | ---: | ---: |
| Cold connect (LAN direct Tailscale) | **5.2 ms** | 1.11 s | **213×** |
| Cold connect (121 ms WAN, SSH) | **497 ms** | 6.44 s | **13×** |
| List `/etc` with attrs, LAN (uncached / cached) | **1.3 ms** / **170 µs** | 167 ms | **126×** / **982×** |
| Open 562 KB file, LAN (uncached / cached) | **13.2 ms** / **379 µs** | 318 ms | **24×** / **839×** |
| Open file or list `/etc`, 121 ms WAN (1 RTT / cached) | **122 ms** / **62 µs** | 1.28 s | **10×** / **20,600×** |
| 20× `file-attributes` (LAN / 121 ms WAN) | **140 µs** / **190 µs** | 33 ms / 151 ms | **235×** / **795×** |

### T3Code

Romacs's built-in agent orchestration module is heavily inspired by
[T3Code](https://github.com/pingdotgg/t3code).  Like T3Code, Romacs works as an
ADE by wrapping existing agent harnesses (Claude Code, Codex, `agy`) across git
worktrees rather than replacing them with a custom agent loop.

Where Romacs differs is the process architecture and the tools it exposes to
those harnesses:

- **Out-of-process supervision and MCP relay.**  `romacs-agent-host` supervises
  every harness in its own process over NDJSON on a Unix socket, and
  `romacs-mcp` runs as a separate stdio-to-Unix-socket relay with automatic
  reconnect.  Harnesses stay alive and keep their MCP connection across live
  Lisp updates and full Romacs restarts (with `romacs-keeper` carrying session
  state).
- **Orchestration and machine tools.**  Through MCP, harnesses get cross-harness
  delegation in isolated worktrees, mid-turn steering, reactive wakes (no
  polling), multi-account quota pools with mid-task switching, and persistent
  `systemd`/file watches — plus direct access to the live Lisp machine itself:
  buffers, windows, open PDFs, live Lisp eval, live ERT runs, and supervised
  restarts.

<!-- agentbench-chatgpt-begin -->
### ChatGPT desktop

With the same model on both sides (GPT-6.2 Sol, high reasoning), an agent
using Romacs's browser finishes everyday web tasks such as shopping,
comparing prices and looking up opening hours, flights and trains about
**15% faster** than the ChatGPT desktop app's built-in browser, and reads
about half as much page text to do it.

| | ChatGPT desktop | Romacs |
| --- | ---: | ---: |
| Everyday tasks solved | 7/7 | 7/7 |
| Total time | 176 s | **147 s** |
| Time spent in browser tools | 70 s | **41 s** |
<!-- agentbench-chatgpt-end -->

<!-- agentbench-wins-begin -->
### Playwright MCP and Chrome DevTools MCP

Against the common browser tools for agents (Claude Opus 5.5), Romacs
solves the same tasks with about **30% fewer tool calls** and slightly
faster, while offering half as many tools.

Romacs also browses with no visible window and doesn't get blocked: libcef
renders its pages off-screen, so sites see an ordinary Chrome.  Run headless
to stay out of the way, Playwright and Chrome DevTools get turned away by
shops that block headless Chrome.

| | Romacs | Playwright MCP | Chrome DevTools MCP |
| --- | ---: | ---: | ---: |
| Tasks solved | 45/45 | 45/45 | 45/45 |
| Total time | **204 s** | 229 s | 231 s |
| Tool calls | **77** | 108 | 114 |

Method, per-task results and losses: [crates/romacs-vm-gui/harness/README.md](crates/romacs-vm-gui/harness/README.md).
<!-- agentbench-wins-end -->

## Install

```sh
curl -fsSL https://thanosapollo.org/romacs/install.sh | bash
```

Romacs runs on x86_64 and aarch64 Linux with glibc 2.39 or newer, such as Ubuntu 24.04,
Debian 13 and Arch, in a Wayland or X11 session with a Vulkan driver (on aarch64,
startup world images require a 47- or 48-bit VA kernel; narrower VA kernels fall
back to booting from source).  The installer
checks the download against its `SHA256SUMS`, installs under `~/.local`, and
asks before using `sudo`, only to add missing system libraries.

The installer links `romacs`, `romacs-mcp` (editor tools over stdio) and
`romacs-relay` (remote agent sessions) in `~/.local/bin`. The editor finds
`romacs-attach-tool` beside its binary. Installing starts no services.

The same command installs Romacs on an Apple silicon Mac: Romacs.app in
`~/Applications`, and the same programs linked into `~/.local/bin`.
It asks before running `brew install fontconfig freetype` when they are
missing.

The built-in browser runs on CEF, which Romacs does not bundle. Where the
system has none, the installer offers a pinned CEF build, on Linux and on
a Mac alike, and puts it in `~/.local/share/romacs/cef`: `--with-cef` or
`--yes` installs it without asking, and `--no-cef` skips it.

Options go after `bash -s --`.  `--uninstall` removes Romacs and leaves
your init and data:

```sh
curl -fsSL https://thanosapollo.org/romacs/install.sh | bash -s -- --uninstall
```

## Editing style

Romacs starts with **Enlightened (Emacs)**. On the welcome screen, press
`V` for **Evil (Vim)**, `H` for **Hybrid**, or `E` to return to Emacs. Clicking a
style works too. Each choice takes effect immediately and is saved for next time.
Both Vim styles are experimental. Press Space in Normal state to explore
the leader menu. In an agent chat,
press `i` to write and Escape twice to return to the transcript. Evil ships with
Romacs and works offline. See [editing styles and keymaps](doc/ui.org#vim-editing-with-evil)
for Hybrid, project shortcuts and custom bindings.

## Development

`master` is the public development branch. For a stable build, use a
[tagged release](https://github.com/romacs-org/romacs/releases/latest).

Report bugs and propose changes in [GitHub Issues](https://github.com/romacs-org/romacs/issues).
Branch from `master` and open pull requests against it. I integrate changes
locally on `beta` and run that build myself before advancing `master`.
Your commits may be on `beta` for a while before they show up here.

## Build and run

On Linux with a Wayland or X11 session, install the Rust toolchain specified in
`rust-toolchain.toml` and the native dependencies in `nix/dependencies.nix`.

From the repository root:

```sh
tools/romacs
```

The launcher builds the editor and its companion programs. To build without
starting the editor, run `tools/build-release`.

To register this checkout with your desktop and show its icon in the dock,
run `python3 tools/install-desktop`. Keep the checkout in place while using
its launcher.

If you already have a launcher at `~/.local/bin/romacs` for an unpacked
build, `python3 tools/install-desktop --runtime DIR` registers its desktop
entry and icon without replacing the launcher. Pass a stable symlink to
the build as `DIR` to keep the icon in sync when switching builds.

On an Apple silicon Mac, install the Rust toolchain and, from Homebrew,
`pkgconf fontconfig freetype`. Build Romacs.app and drag it to
/Applications:

```sh
tools/build-release
tools/make-macos-app target/release dist
open dist
```

An app built on your own Mac opens with no Gatekeeper warning. The
command-line programs are inside it: put
`/Applications/Romacs.app/Contents/Resources/bin` on your `PATH` to run
`romacs`. Started from Finder, Romacs has the system's `PATH`, not your
shell's; set `exec-path` in your init file for programs such as Homebrew's.
For the built-in browser, add an unpacked CEF macOS distribution (the
minimal build `tools/install.sh` pins) to `romacs-browser-cef-path`.

See [NOTICE](NOTICE) for Romacs's relation to GNU Emacs.

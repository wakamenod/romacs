#!/usr/bin/env bash
# Install Romacs for the current user on x86_64 or aarch64 Linux, or on an
# Apple silicon Mac.
#
#   curl -fsSL https://thanosapollo.org/romacs/install.sh | bash
#
# Arguments, after `bash -s --' when piped:
#
#   --with-cef    install the CEF browser runtime if missing
#   --no-cef      skip CEF browser runtime setup
#   --yes, -y     accept prompts non-interactively (installs CEF unless --no-cef)
#   --no-compile  accepted for compatibility (nothing compiles at install)
#   --uninstall   remove the installation; your init and data stay
#   --help, -h    show this usage summary
#
# Environment overrides (useful for offline or CI testing):
#
#   ROMACS_RELEASES         base URL for Romacs release downloads
#   ROMACS_OS_RELEASE       colon-separated os-release files, the first readable
#                           one read (default: /etc/os-release:/usr/lib/os-release)
#   ROMACS_CEF_URL          override CEF minimal tarball URL
#   ROMACS_CEF_SHA256       expected SHA-256 hex digest for the CEF archive
#   ROMACS_CEF_SEARCH_PATH  colon-separated CEF runtime search directories
#   ROMACS_LDCONFIG         override ldconfig binary for library checks
#   ROMACS_VULKAN_ICD_DIR   override Vulkan ICD directory check
#   ROMACS_TTY              readable input file for scripted prompt testing
#   ROMACS_HOMEBREW_OPT     override Homebrew's opt directory (macOS)
#   NO_COLOR                non-empty disables ANSI colors
#
# It verifies the release against its SHA256SUMS and installs under
# ~/.local. Romacs's first start prepares its startup image, which its
# window shows as it goes, and its Lisp compiles in the background while
# it is idle (lisp/session/romacs-precompile.el). It asks before using
# sudo, and only to install missing system libraries or Arch's cef
# package. The whole script runs inside `main', so a truncated download
# executes nothing.
#
# On a Mac it installs ~/Applications/Romacs.app and links `romacs' and the
# companions in the app's Contents/Resources/bin into ~/.local/bin; it asks
# before running `brew install' for the fontconfig and freetype the app
# links. The browser runtime is CEF's macOS framework, placed where Linux's
# goes. curl marks nothing it downloads with com.apple.quarantine, so
# Gatekeeper does not stop the ad-hoc-signed app, and this touches no
# extended attribute. It runs in macOS's bash 3.2.
set -euo pipefail

releases=${ROMACS_RELEASES:-https://github.com/romacs-org/romacs/releases}
arch=''
name=''
opt=$HOME/.local/opt
prefix=''
bin=$HOME/.local/bin
# XDG: a relative XDG_DATA_HOME is invalid and ignored.
case ${XDG_DATA_HOME:-} in
    /*) data_home=$XDG_DATA_HOME ;;
    *)  data_home=$HOME/.local/share ;;
esac
cef_dir=$data_home/romacs/cef
cef_marker=.romacs-installer-managed
launcher=$bin/romacs
companions=(romacs-mcp romacs-relay)
install_lock=$HOME/.local/.romacs-install.lock
desktop_path=applications/romacs.desktop
icon_path=icons/hicolor/scalable/apps/romacs.svg
desktop_file=$data_home/$desktop_path
icon_file=$data_home/$icon_path
# The files outside $prefix a release writes; a rollback puts each back.
integration=("$launcher" "$desktop_file" "$icon_file")
legacy_desktop=()
staging=''
icon_tmp=''
desktop_tmp=''
placing=0
release_committed=0
cef_staging=''
cef_old=''
# What a CEF runtime holds, for messages (`init_macos_cef').
cef_runtime_files='libcef.so and icudtl.dat'
work=''
min_glibc=2.39
# The release's bin/, which ~/.local/bin links into (`init_platform').
release_bin=''
# macOS: 1 on a Mac (`init_platform'), and where its app goes.
macos=0
apps=$HOME/Applications
cef_framework='Chromium Embedded Framework.framework'

# Pinned stable CEF minimal Linux builds (API >= 15100; matches Arch's CEF 158).
default_cef_version='158.0.7+g8900448+chromium-158.0.8127.108'
default_cef_url=''
default_cef_sha256=''
default_cef_url_x86_64='https://cef-builds.spotifycdn.com/cef_binary_158.0.7%2Bg8900448%2Bchromium-158.0.8127.108_linux64_minimal.tar.bz2'
default_cef_sha256_x86_64='c3000d1c405d083ecc8607908a1c211a1ea069c208a129de32d1fdf462381085'
default_cef_url_aarch64='https://cef-builds.spotifycdn.com/cef_binary_158.0.7%2Bg8900448%2Bchromium-158.0.8127.108_linuxarm64_minimal.tar.bz2'
default_cef_sha256_aarch64='db98ffce22dc76d5cadc4a5ca3df0b861a17515d597d05112c7966511352e405'
# The same version's macOS framework, for Apple silicon (`init_macos_cef').
default_cef_url_macos='https://cef-builds.spotifycdn.com/cef_binary_158.0.7%2Bg8900448%2Bchromium-158.0.8127.108_macosarm64_minimal.tar.bz2'
default_cef_sha256_macos='45a375d112040bd5b1aa38df1dedb6152b5bc44fd5cf5ee5fca85a3050aa7647'

libraries=(libfontconfig.so.1 libfreetype.so.6 libz.so.1 libwayland-client.so.0
           libxkbcommon.so.0 libvulkan.so.1 libX11.so.6 libX11-xcb.so.1
           libxcb.so.1 libXi.so.6 libxkbcommon-x11.so.0)

cef_libraries=(libnss3.so libnspr4.so libatk-1.0.so.0 libatk-bridge-2.0.so.0
               libcups.so.2 libdrm.so.2 libgbm.so.1 libasound.so.2
               libdbus-1.so.3 libXcomposite.so.1 libXdamage.so.1 libXfixes.so.3
               libXrandr.so.2 libpango-1.0.so.0 libcairo.so.2 libatspi.so.0)

# Style tokens initialized by `init_style' inside `main'.
c_reset='' c_bold='' c_dim='' c_cyan='' c_green='' c_yellow=''
e_reset='' e_yellow='' e_red=''

# Runtime state initialized inside `main'.
auto_yes=0
detected_glibc=''
distro_family='unknown'
distro_name='Linux'
prompt_answer=''

init_style() {
    if [ -t 1 ] && [ -z "${NO_COLOR:-}" ] && [ "${TERM:-}" != dumb ]; then
        c_reset=$'\033[0m'
        c_bold=$'\033[1m'
        c_dim=$'\033[2m'
        c_cyan=$'\033[36m'
        c_green=$'\033[32m'
        c_yellow=$'\033[33m'
    fi
    if [ -t 2 ] && [ -z "${NO_COLOR:-}" ] && [ "${TERM:-}" != dumb ]; then
        e_reset=$'\033[0m'
        e_yellow=$'\033[33m'
        e_red=$'\033[31m'
    fi
}

say()  { printf '%s•%s %s\n' "${c_cyan}${c_bold}" "$c_reset" "$*"; }
ok()   { printf '%s✓%s %s\n' "${c_green}${c_bold}" "$c_reset" "$*"; }
warn() { printf '%s!%s %s\n' "$e_yellow" "$e_reset" "$*" >&2; }
die()  { printf '%s✗%s %s\n' "$e_red" "$e_reset" "$*" >&2; exit 1; }

usage() {
    cat <<'EOF'
Usage: install.sh [OPTIONS]

Install Romacs for the current user on x86_64 or aarch64 Linux, or on an
Apple silicon Mac.

Options:
  --with-cef    Install the CEF browser runtime if missing
  --no-cef      Skip CEF browser runtime setup
  --yes, -y     Accept prompts non-interactively (installs CEF unless --no-cef)
  --no-compile  Accepted for compatibility (no-op)
  --uninstall   Remove the installation (keeps your init and data)
  --help, -h    Show this help message
EOF
}

print_banner() {
    printf '%s' "${c_cyan}${c_bold}"
    cat <<'EOF'
  ____
 |  _ \ ___  _ __ ___   __ _  ___ ___
 | |_) / _ \| '_ ` _ \ / _` |/ __/ __|
 |  _ < (_) | | | | | | (_| | (__\__ \
 |_| \_\___/|_| |_| |_|\__,_|\___|___/
EOF
    printf '%s  %sLisp machine · GPU GUI · first-class agents%s\n\n' \
        "$c_reset" "$c_dim" "$c_reset"
}

# The latest stable release download URL.
release_url() {
    printf '%s/latest/download\n' "$releases"
}

# True when dotted version $1 is at least $2.
version_at_least() {
    [ "$(printf '%s\n%s\n' "$2" "$1" | sort -V | head -n1)" = "$2" ]
}

# The os-release file: /etc's, else the vendor one os-release(5) falls back to.
os_release_file() {
    local file
    local -a files=()
    IFS=: read -r -a files <<<"${ROMACS_OS_RELEASE:-/etc/os-release:/usr/lib/os-release}"
    for file in "${files[@]}"; do
        if [ -r "$file" ]; then
            printf '%s' "$file"
            return
        fi
    done
}

# Read a KEY=VALUE field from os-release without sourcing untrusted code.
read_os_release_field() {
    local file key=$1 line val=''
    file=$(os_release_file)
    [ -r "$file" ] || return 0
    while IFS= read -r line || [ -n "$line" ]; do
        case $line in
            "$key="*)
                val=${line#*=}
                val=${val#\"}; val=${val%\"}
                val=${val#\'}; val=${val%\'}
                ;;
        esac
    done <"$file"
    printf '%s' "$val"
}

detect_distro() {
    local id id_like pretty tokens
    id=$(read_os_release_field ID)
    id_like=$(read_os_release_field ID_LIKE)
    pretty=$(read_os_release_field PRETTY_NAME)
    distro_name=${pretty:-${id:-Linux}}
    tokens=" ${id,,} ${id_like,,} "
    case $tokens in
        *' arch '*) distro_family=arch ;;
        *' debian '* | *' ubuntu '*) distro_family=debian ;;
        *' fedora '* | *' rhel '* | *' centos '* | *' rocky '* | *' almalinux '*) distro_family=fedora ;;
        *' opensuse'* | *' suse '*) distro_family=opensuse ;;
        *' void '*) distro_family=void ;;
        *) distro_family=unknown ;;
    esac
    # A derivative that names no parent still has its parent's package manager.
    if [ "$distro_family" = unknown ]; then
        if command -v pacman >/dev/null 2>&1; then
            distro_family=arch
        elif command -v apt-get >/dev/null 2>&1; then
            distro_family=debian
        fi
    fi
}

init_platform() {
    if [ "$(uname -s)" = Darwin ]; then
        init_macos
        return
    fi
    arch=$(uname -m)
    name=romacs-$arch-linux
    prefix=$opt/$name
    release_bin=$prefix/bin
    case $arch in
        x86_64)
            default_cef_url=$default_cef_url_x86_64
            default_cef_sha256=$default_cef_sha256_x86_64
            ;;
        aarch64)
            default_cef_url=$default_cef_url_aarch64
            default_cef_sha256=$default_cef_sha256_aarch64
            ;;
    esac
}

check_platform() {
    [ "$(uname -s)" = Linux ] || die "Romacs needs Linux; this is $(uname -s)."
    case $arch in
        x86_64 | aarch64) ;;
        *) die "releases are x86_64 and aarch64 only; this is $arch. See README.md to build from source." ;;
    esac
    detected_glibc=$(getconf GNU_LIBC_VERSION 2>/dev/null | awk '{print $2}') || true
    [ -n "$detected_glibc" ] || die "releases need glibc; this system has another C library. See README.md to build from source."
    version_at_least "$detected_glibc" "$min_glibc" ||
        die "releases need glibc $min_glibc or newer; this system has $detected_glibc (Ubuntu 24.04, Debian 13 or newer work)."
}

# Space-separated distro packages for KIND (core or cef).
distro_packages() {
    local family=$1 kind=$2
    case "$family:$kind" in
        arch:core)
            printf '%s\n' 'fontconfig freetype2 zlib wayland libxkbcommon libxkbcommon-x11 libx11 libxcb libxi vulkan-icd-loader vulkan-swrast ttf-dejavu' ;;
        debian:core)
            printf '%s\n' 'libfontconfig1 libfreetype6 zlib1g libwayland-client0 libxkbcommon0 libxkbcommon-x11-0 libx11-6 libx11-xcb1 libxcb1 libxi6 libvulkan1 mesa-vulkan-drivers fonts-dejavu-core' ;;
        fedora:core)
            printf '%s\n' 'fontconfig freetype zlib libwayland-client libxkbcommon libxkbcommon-x11 libX11 libX11-xcb libxcb libXi vulkan-loader mesa-vulkan-drivers dejavu-sans-fonts' ;;
        opensuse:core)
            printf '%s\n' 'fontconfig libfreetype6 libz1 libwayland-client0 libxkbcommon0 libxkbcommon-x11-0 libX11-6 libX11-xcb1 libxcb1 libXi6 libvulkan1 dejavu-fonts' ;;
        void:core)
            printf '%s\n' 'fontconfig freetype zlib wayland libxkbcommon libxkbcommon-x11 libX11 libxcb libXi vulkan-loader dejavu-fonts-ttf' ;;
        arch:cef)
            printf '%s\n' 'nss nspr at-spi2-core libcups libdrm mesa alsa-lib dbus libxcomposite libxdamage libxfixes libxrandr pango cairo' ;;
        # The t64 names are right on every apt system glibc $min_glibc admits
        # (Ubuntu 24.04+, Debian 13+); the plain names are virtual there.
        debian:cef)
            printf '%s\n' 'libnss3 libnspr4 libatk1.0-0t64 libatk-bridge2.0-0t64 libcups2t64 libdrm2 libgbm1 libasound2t64 libdbus-1-3 libxcomposite1 libxdamage1 libxfixes3 libxrandr2 libpango-1.0-0 libcairo2 libatspi2.0-0t64' ;;
        fedora:cef)
            printf '%s\n' 'nss nspr atk at-spi2-atk at-spi2-core cups-libs libdrm mesa-libgbm alsa-lib dbus-libs libXcomposite libXdamage libXfixes libXrandr pango cairo' ;;
        opensuse:cef)
            printf '%s\n' 'mozilla-nss mozilla-nspr libatk-1_0-0 libatk-bridge-2_0-0 libcups2 libdrm2 libgbm1 libasound2 libdbus-1-3 libXcomposite1 libXdamage1 libXfixes3 libXrandr2 libpango-1_0-0 libcairo2 libatspi0' ;;
        void:cef)
            printf '%s\n' 'nss nspr atk at-spi2-atk at-spi2-core libcups libdrm mesa alsa-lib dbus-libs libXcomposite libXdamage libXfixes libXrandr pango cairo' ;;
    esac
}

is_root() {
    [ "$(id -u)" -eq 0 ]
}

# True when this script can run a command as root: it is root, or has sudo.
# Stock Debian with a root password has no sudo.
can_run_as_root() {
    is_root || command -v sudo >/dev/null 2>&1
}

# The command a person runs to install FAMILY's space-separated PKGS: plain
# as root, through sudo where there is one, else through su.
install_command() {
    local family=$1 pkgs=$2 sudo='' command
    [ -n "$pkgs" ] || return 0
    if ! is_root && command -v sudo >/dev/null 2>&1; then
        sudo='sudo '
    fi
    case $family in
        arch)     command="${sudo}pacman -S --needed $pkgs" ;;
        debian)   command="${sudo}apt-get update && ${sudo}apt-get install -y $pkgs" ;;
        fedora)   command="${sudo}dnf install -y $pkgs" ;;
        opensuse) command="${sudo}zypper --non-interactive install $pkgs" ;;
        void)     command="${sudo}xbps-install -Sy $pkgs" ;;
        *)        return 0 ;;
    esac
    if is_root || [ -n "$sudo" ]; then
        printf '%s\n' "$command"
    else
        printf 'su -c "%s"\n' "$command"
    fi
}

# The install command for FAMILY and KIND (core or cef).
package_command() {
    install_command "$1" "$(distro_packages "$1" "$2")"
}

# True when the controlling terminal can be opened, whatever stdout is.
have_tty() {
    { : </dev/tty; } 2>/dev/null
}

# Run "$@" as root, its input the terminal when there is one (stdin may be
# the piped script).
# A command ended by Ctrl-C (130) ends the install as one.
run_sudo() {
    local status=0
    local -a elevate=()
    is_root || elevate=(sudo)
    if [ -z "${ROMACS_TTY:-}" ] && have_tty; then
        "${elevate[@]}" "$@" </dev/tty || status=$?
    else
        "${elevate[@]}" "$@" || status=$?
    fi
    [ "$status" -ne 130 ] || interrupted
    return "$status"
}

# Install pacman packages "$@", unattended under --yes.
pacman_install() {
    local -a flags=(-S --needed)
    if [ "$auto_yes" -eq 1 ]; then
        flags+=(--noconfirm)
    fi
    run_sudo pacman "${flags[@]}" "$@"
}

# One broken third-party repository fails `apt-get update' (apt's error
# status, 100); the lists it did fetch still serve the install.  Any other
# failure (sudo refused, Ctrl-C at its prompt) stops.
apt_update() {
    local status=0
    run_sudo apt-get update || status=$?
    [ "$status" -ne 100 ] && return "$status"
    warn "apt-get update failed; installing from the package lists apt has."
}

run_install_packages() {
    local family=$1 pkgs=$2
    local -a pkg_list=()
    [ -n "$pkgs" ] || return 1
    read -r -a pkg_list <<<"$pkgs"
    case $family in
        arch)     pacman_install "${pkg_list[@]}" ;;
        debian)
            apt_update || return
            run_sudo env DEBIAN_FRONTEND=noninteractive apt-get install -y "${pkg_list[@]}"
            ;;
        fedora)   run_sudo dnf install -y "${pkg_list[@]}" ;;
        opensuse) run_sudo zypper --non-interactive install "${pkg_list[@]}" ;;
        void)     run_sudo xbps-install -Sy "${pkg_list[@]}" ;;
        *)        return 1 ;;
    esac
}

# Ask to run COMMAND, which installs FAMILY's PKGS, and run it on yes.  False
# when declined, impossible (no sudo, no terminal) or failed.
offer_install() {
    local family=$1 pkgs=$2 command=$3
    can_run_as_root || return 1
    confirm_no "Run '$command'?" || return 1
    run_install_packages "$family" "$pkgs" && return 0
    if [ "$family" = arch ]; then
        warn "pacman failed; if a mirror returned 404, run 'sudo pacman -Syu' first."
    fi
    return 1
}

is_interactive() {
    if [ -n "${ROMACS_TTY:-}" ]; then
        [ -r "$ROMACS_TTY" ]
        return
    fi
    have_tty
}

read_prompt() {
    prompt_answer=''
    if [ -n "${ROMACS_TTY:-}" ]; then
        printf '%s ' "$1" >&2
        read -r prompt_answer <&9 || prompt_answer=''
    else
        printf '%s ' "$1" >/dev/tty
        read -r prompt_answer </dev/tty || prompt_answer=''
    fi
}

confirm_no() {
    [ "$auto_yes" -eq 1 ] && return 0
    is_interactive || return 1
    read_prompt "$1 [y/N]"
    case $prompt_answer in [yY]*) return 0 ;; *) return 1 ;; esac
}

confirm_yes() {
    [ "$auto_yes" -eq 1 ] && return 0
    is_interactive || return 1
    read_prompt "$1 [Y/n]"
    case $prompt_answer in '' | [yY]*) return 0 ;; *) return 1 ;; esac
}

ldconfig_cache() {
    if [ -n "${ROMACS_LDCONFIG:-}" ]; then
        "$ROMACS_LDCONFIG" -p 2>/dev/null || true
    else
        PATH=/usr/sbin:/sbin:/usr/bin:/bin:$PATH ldconfig -p 2>/dev/null || true
    fi
}

# Libraries from "$@" that the dynamic linker cache does not list.
missing_from_list() {
    local known library
    known=$(ldconfig_cache)
    for library in "$@"; do
        grep -qF "$library" <<<"$known" || printf '%s\n' "$library"
    done
}

install_libraries() {
    local missing command
    missing=$(missing_from_list "${libraries[@]}")
    [ -n "$missing" ] || return 0
    warn "missing system libraries: $(tr '\n' ' ' <<<"$missing")"
    command=$(package_command "$distro_family" core)
    [ -n "$command" ] || die "install them with your package manager, then run this again."
    offer_install "$distro_family" "$(distro_packages "$distro_family" core)" "$command" ||
        die "run '$command', then run this again."
    ok "System libraries installed"
}

# Refuse early, naming the package, when a tool the install runs is missing
# (a minimal container, or `wget | bash').
check_tools() {
    local tool command
    local -a missing=() pkgs=()
    for tool in curl tar gzip sha256sum mktemp flock cmp; do
        command -v "$tool" >/dev/null 2>&1 && continue
        missing+=("$tool")
        case $tool in
            sha256sum | mktemp) pkgs+=(coreutils) ;;
            flock)     pkgs+=(util-linux) ;;
            cmp)       pkgs+=(diffutils) ;;
            *)         pkgs+=("$tool") ;;
        esac
    done
    [ ${#missing[@]} -eq 0 ] && return 0
    warn "the installer needs ${missing[*]}, which this system lacks."
    command=$(install_command "$distro_family" "${pkgs[*]}")
    [ -n "$command" ] || die "install ${missing[*]} with your package manager, then run this again."
    offer_install "$distro_family" "${pkgs[*]}" "$command" ||
        die "run '$command', then run this again."
}

# True when DIR holds a valid CEF runtime (flat or Release/Resources layout).
cef_dir_valid() {
    local dir=$1
    if [ -f "$dir/libcef.so" ] && [ -f "$dir/icudtl.dat" ]; then
        return 0
    fi
    [ -f "$dir/Release/libcef.so" ] && [ -f "$dir/Resources/icudtl.dat" ]
}

cef_search_paths() {
    if [ -n "${ROMACS_CEF_SEARCH_PATH:-}" ]; then
        local dir
        local -a dirs=()
        IFS=':' read -r -a dirs <<<"$ROMACS_CEF_SEARCH_PATH"
        for dir in "${dirs[@]}"; do
            [ -n "$dir" ] && printf '%s\n' "$dir"
        done
        return
    fi
    printf '%s\n' /usr/lib/cef /usr/lib64/cef /usr/local/lib/cef "$cef_dir"
}

find_cef_runtime() {
    local dir
    while IFS= read -r dir; do
        if cef_dir_valid "$dir"; then
            printf '%s\n' "$dir"
            return 0
        fi
    done < <(cef_search_paths)
    return 1
}

cef_target_sha256() {
    printf '%s\n' "${ROMACS_CEF_SHA256:-$default_cef_sha256}"
}

# True when DIR is this installer's managed CEF and its recorded SHA-256
# differs from the target archive's (including empty markers from earlier
# releases).  System and hand-installed runtimes are never touched.
cef_needs_update() {
    local dir=$1 marker current target
    [ "$dir" = "$cef_dir" ] || return 1
    marker=$dir/$cef_marker
    [ -f "$marker" ] || return 1
    current=$(tr -d '[:space:]' <"$marker" 2>/dev/null || true)
    target=$(cef_target_sha256)
    [ "$current" != "$target" ]
}

curl_download() {
    if [ -t 2 ]; then
        curl -fL --progress-bar -o "$1" "$2"
    else
        curl -fsSL -o "$1" "$2"
    fi
}

# FILE with $HOME shown as ~, for messages.
tilde() {
    case $1 in
        "$HOME"/*) printf '~%s' "${1#"$HOME"}" ;;
        *) printf '%s' "$1" ;;
    esac
}

# Verify FILE in DIR against its single entry in DIR/SHA256SUMS.
verify_release_checksum() {
    local dir=$1 file=$2 entry
    entry=$(awk -v f="$file" 'NF == 2 && ($2 == f || $2 == "*" f) { print; n++ } END { exit (n == 1 ? 0 : 1) }' "$dir/SHA256SUMS") || return 1
    (cd "$dir" && printf '%s\n' "$entry" | sha256sum --check --quiet - >/dev/null 2>&1)
}

# Download the latest release to directory $1 and verify it.
fetch_release() {
    local url size
    url=$(release_url)
    say "Downloading Romacs"
    curl_download "$1/$name.tar.gz" "$url/$name.tar.gz" ||
        die "couldn't download $url/$name.tar.gz; check your connection and run this again."
    curl -fsSL -o "$1/SHA256SUMS" "$url/SHA256SUMS" ||
        die "couldn't download $url/SHA256SUMS; check your connection and run this again."
    verify_release_checksum "$1" "$name.tar.gz" ||
        die "the download doesn't match its SHA256SUMS; nothing was installed."
    size=$(apparent_size "$1/$name.tar.gz")
    ok "Verified $name.tar.gz ($size) against SHA256SUMS"
}

# FILE's size for a person, as GNU du's apparent size; BSD du's -A.
apparent_size() {
    if [ "$macos" -eq 1 ]; then
        du -Ah "$1" | awk '{print $1}'
    else
        du -h --apparent-size "$1" | cut -f1
    fi
}

link_is_ours() {
    [ -L "$bin/$1" ] && [ "$(readlink "$bin/$1")" = "$release_bin/$1" ]
}

check_link() {
    local path=$bin/$1
    [ ! -e "$path" ] && [ ! -L "$path" ] && return 0
    link_is_ours "$1" || die "$(tilde "$path") already exists and isn't this installer's; move it and run this again."
}

# LAUNCHER as one Exec argument of a desktop entry (Desktop Entry spec, "The
# Exec key"): quoted, with " ` $ \ escaped inside the quotes and % doubled,
# then every backslash doubled again and newline, return and tab escaped for
# the string value.
desktop_exec_arg() {
    local arg=$1
    arg=${arg//\\/\\\\}
    arg=${arg//\"/\\\"}
    arg=${arg//\`/\\\`}
    arg=${arg//\$/\\\$}
    arg=${arg//%/%%}
    arg=${arg//\\/\\\\}
    arg=${arg//$'\n'/\\n}
    arg=${arg//$'\r'/\\r}
    arg=${arg//$'\t'/\\t}
    printf '"%s"' "$arg"
}

# The release's desktop entry, its Exec running the launcher by path (a
# desktop session's PATH often lacks ~/.local/bin).
write_desktop_entry() {
    local line exec
    exec=$(desktop_exec_arg "$launcher")
    while IFS= read -r line || [ -n "$line" ]; do
        case $line in
            'Exec=romacs' | 'Exec=romacs '*) line="Exec=$exec${line#Exec=romacs}" ;;
        esac
        printf '%s\n' "$line"
    done <"$prefix/share/$desktop_path"
}

# An older installer always wrote both files in ~/.local/share. Compare
# them to the installed release before moving or removing them.
desktop_asset_is_ours() {
    [ -f "$1" ] && [ ! -L "$1" ] && [ -f "$prefix/share/$2" ] || return 1
    command -v cmp >/dev/null 2>&1 || die 'comparing desktop files requires cmp (diffutils).'
    case $2 in
        *.desktop) write_desktop_entry | cmp -s - "$1" ;;
        *) cmp -s "$prefix/share/$2" "$1" ;;
    esac && return 0
    [ "$?" -eq 1 ] || die "cmp failed while checking $(tilde "$1")."
    return 1
}

prepare_desktop_move() {
    local path old new
    [ "$data_home" != "$HOME/.local/share" ] || return 0
    for path in "$desktop_path" "$icon_path"; do
        new=$data_home/$path
        old=$HOME/.local/share/$path
        if [ -e "$new" ] || [ -L "$new" ]; then
            desktop_asset_is_ours "$new" "$path" ||
                die "$(tilde "$new") already exists and isn't this installer's; move it and run this again."
        fi
        if [[ ! "${old%/*}" -ef "${new%/*}" ]] && desktop_asset_is_ours "$old" "$path"; then
            legacy_desktop+=("$old")
        fi
    done
    integration+=("${legacy_desktop[@]}")
}

# Hold the install lock until this installer exits, so that two installs,
# or an install and an uninstall, never look at or change a release at once.
lock_install() {
    mkdir -p -- "${install_lock%/*}"
    exec 7>>"$install_lock"
    flock -n 7 && return 0
    say "Waiting for another Romacs install to finish"
    flock -w 600 7 || die "another Romacs install held $(tilde "$install_lock") for 10 minutes; nothing was changed."
}

# Replace the installation with the tree in archive $1, so no file of an
# older release remains.  Nothing counts until `release_committed': a
# failure or Ctrl-C before it rolls back (`rollback_release').
place_release() {
    local i helper
    lock_install
    check_link romacs
    prepare_desktop_move
    mkdir -p -- "$opt" "$bin" "${desktop_file%/*}" "${icon_file%/*}"
    staging=$(mktemp -d "$opt/.romacs-new.XXXXXX")
    tar -xzf "$1" -C "$staging" || die "couldn't unpack the release; nothing was installed."
    [ -x "$staging/$name/bin/romacs" ] || die "the archive holds no bin/romacs; nothing was installed."
    for helper in "${companions[@]}"; do
        if [ -x "$staging/$name/bin/$helper" ] || link_is_ours "$helper"; then
            check_link "$helper"
            integration+=("$bin/$helper")
        fi
    done
    for i in "${!integration[@]}"; do
        if [ -e "${integration[i]}" ] || [ -L "${integration[i]}" ]; then
            cp -P -- "${integration[i]}" "$staging/saved.$i"
        fi
    done
    if [ -e "$prefix" ]; then mv -T -- "$prefix" "$staging/old"; fi
    placing=1
    mv -T -- "$staging/$name" "$prefix" || die "couldn't place the new release."
    ln -sfn -- "$prefix/bin/romacs" "$launcher"
    for helper in "${companions[@]}"; do
        if [ -x "$prefix/bin/$helper" ]; then
            ln -sfn -- "$prefix/bin/$helper" "$bin/$helper"
        elif link_is_ours "$helper"; then
            rm -f -- "$bin/$helper"
        fi
    done
    # Each is written beside its destination and renamed into place: one
    # that is a symlink is replaced, never written through.
    icon_tmp=$(mktemp "${icon_file%/*}/.romacs-install.XXXXXX")
    cp -- "$prefix/share/$icon_path" "$icon_tmp"
    chmod 0644 -- "$icon_tmp"
    mv -T -- "$icon_tmp" "$icon_file"
    icon_tmp=''
    desktop_tmp=$(mktemp "${desktop_file%/*}/.romacs-install.XXXXXX")
    write_desktop_entry >"$desktop_tmp"
    chmod 0644 -- "$desktop_tmp"
    mv -T -- "$desktop_tmp" "$desktop_file"
    desktop_tmp=''
    if [ "${#legacy_desktop[@]}" -gt 0 ]; then rm -f -- "${legacy_desktop[@]}"; fi
    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database -q "${desktop_file%/*}" || true
    fi
    release_committed=1
    ok "Installed to $(tilde "$prefix")"
}

# Undo an uncommitted `place_release': its release out, and the release
# and launcher and desktop files it moved aside or replaced back.  Every step
# is checked; when one fails, what it saved stays in $staging, each path
# printed, and this is false so that the caller keeps $staging.
rollback_release() {
    local i ok=1 restored=0
    [ -n "$staging" ] && [ "$release_committed" -eq 0 ] || return 0
    if [ -n "$icon_tmp" ]; then rm -f -- "$icon_tmp" || ok=0; fi
    if [ -n "$desktop_tmp" ]; then rm -f -- "$desktop_tmp" || ok=0; fi
    if [ "$placing" -eq 1 ] && [ -e "$prefix" ]; then
        mv -T -- "$prefix" "$staging/failed" || ok=0
    fi
    if [ -e "$staging/old" ] && [ ! -e "$prefix" ]; then
        if mv -T -- "$staging/old" "$prefix"; then restored=1; else ok=0; fi
    fi
    if [ "$placing" -eq 1 ]; then
        for i in "${!integration[@]}"; do
            if [ -e "$staging/saved.$i" ] || [ -L "$staging/saved.$i" ]; then
                mv -T -- "$staging/saved.$i" "${integration[i]}" || ok=0
            else
                rm -f -- "${integration[i]}" || ok=0
            fi
        done
    fi
    if [ "$ok" -eq 0 ]; then
        warn "couldn't roll the install back fully."
        [ ! -e "$staging/old" ] || warn "the earlier installation is at $staging/old"
        for i in "${!integration[@]}"; do
            if [ -e "$staging/saved.$i" ] || [ -L "$staging/saved.$i" ]; then
                warn "the earlier ${integration[i]} is at $staging/saved.$i"
            fi
        done
        return 1
    fi
    [ "$placing" -eq 1 ] || return 0
    if [ "$restored" -eq 1 ]; then
        warn "rolled back; the earlier installation is as it was."
    else
        warn "rolled back; nothing was installed."
    fi
}

check_cef_libraries() {
    local missing command
    missing=$(missing_from_list "${cef_libraries[@]}")
    [ -n "$missing" ] || return 0
    warn "CEF browser runtime needs missing system libraries: $(tr '\n' ' ' <<<"$missing")"
    command=$(package_command "$distro_family" cef)
    if [ -z "$command" ]; then
        warn "install those libraries with your package manager to use the built-in browser."
        return 0
    fi
    if offer_install "$distro_family" "$(distro_packages "$distro_family" cef)" "$command"; then
        ok "CEF runtime libraries installed"
    else
        warn "the built-in browser needs those libraries; install them later with: $command"
    fi
}

# Publish the CEF runtime of archive $1 at $cef_dir, recording SHA-256 $2 in
# $cef_marker.  Every step is checked: the caller's `||' turns off `set -e'
# here.  A failure leaves any earlier $cef_dir in place.
place_cef() {
    local archive=$1 sha256=$2 parent=${cef_dir%/*} unpack root='' candidate
    mkdir -p -- "$parent" || return 1
    # One installer at a time places CEF; the lock goes with the process.
    if ! { exec 8<"$parent" && flock -w 600 8; }; then
        warn "couldn't lock $parent for the CEF runtime"
        return 1
    fi
    cef_staging=$(mktemp -d "$parent/.cef-new.XXXXXX") || return 1
    unpack=$cef_staging/unpack
    mkdir -- "$unpack" || return 1
    tar -xf "$archive" -C "$unpack" || { warn "couldn't unpack the CEF archive"; return 1; }
    if cef_dir_valid "$unpack"; then
        root=$unpack
    else
        for candidate in "$unpack"/*; do
            if [ -d "$candidate" ] && cef_dir_valid "$candidate"; then
                root=$candidate
                break
            fi
        done
    fi
    [ -n "$root" ] || { warn "the CEF archive holds no valid runtime ($cef_runtime_files)"; return 1; }
    take_cef "$root" "$cef_staging/ready" || return 1
    printf '%s\n' "$sha256" >"$cef_staging/ready/$cef_marker" || return 1
    if [ -e "$cef_dir" ] || [ -L "$cef_dir" ]; then
        cef_old=$parent/.cef-old.${cef_staging##*.}
        mv -T -- "$cef_dir" "$cef_old" || { cef_old=''; return 1; }
    fi
    mv -T -- "$cef_staging/ready" "$cef_dir" || { restore_cef; return 1; }
    if [ -n "$cef_old" ]; then
        rm -rf -- "$cef_old"
        cef_old=''
    fi
    exec 8<&-
}

# Move the runtime in the unpacked tree ROOT to READY, which is not there:
# a distribution's Release/ and Resources/ and its license, else ROOT.
take_cef() {
    local root=$1 ready=$2
    if [ -f "$root/Release/libcef.so" ] && [ -f "$root/Resources/icudtl.dat" ]; then
        mkdir -- "$ready" &&
            mv -- "$root/Release" "$root/Resources" "$ready/" || return 1
        if [ -f "$root/LICENSE.txt" ]; then
            mv -- "$root/LICENSE.txt" "$ready/" || return 1
        fi
    else
        mv -T -- "$root" "$ready" || return 1
    fi
}

# Put the CEF runtime moved aside by `place_cef' back, if none replaced it.
restore_cef() {
    if [ -n "$cef_old" ] && [ ! -e "$cef_dir" ] && [ ! -L "$cef_dir" ]; then
        mv -T -- "$cef_old" "$cef_dir" && cef_old=''
    fi
}

ensure_bzip2() {
    local command
    command -v bzip2 >/dev/null 2>&1 && return 0
    warn "bzip2 is required to unpack the CEF archive."
    command=$(install_command "$distro_family" bzip2)
    if [ -z "$command" ]; then
        warn "install bzip2 with your package manager and run again."
        return 1
    fi
    if offer_install "$distro_family" bzip2 "$command" && command -v bzip2 >/dev/null 2>&1; then
        ok "bzip2 installed"
        return 0
    fi
    warn "install bzip2 and run again: $command"
    return 1
}

# Download, verify and place the pinned (or overridden) CEF runtime.
install_cef_tarball() {
    local work_dir=$1 url sha256 archive
    url=${ROMACS_CEF_URL:-$default_cef_url}
    sha256=$(cef_target_sha256)
    case $url in
        *.bz2)
            ensure_bzip2 || return 1
            ;;
    esac
    archive=$work_dir/cef-runtime.tar
    if [ -n "${ROMACS_CEF_URL:-}" ]; then
        say "Downloading CEF browser runtime"
    else
        say "Downloading CEF browser runtime (${default_cef_version})"
    fi
    curl_download "$archive" "$url" || { warn "couldn't download the CEF runtime"; return 1; }
    printf '%s  %s\n' "$sha256" "$archive" | sha256sum --check --quiet - >/dev/null 2>&1 ||
        { warn "the CEF download doesn't match its SHA-256"; return 1; }
    place_cef "$archive" "$sha256" || return 1
    ok "CEF runtime installed at $(tilde "$cef_dir")"
}

setup_cef() {
    local work_dir=$1 mode=$2 found='' want_cef=0
    if found=$(find_cef_runtime); then
        if ! cef_needs_update "$found"; then
            ok "CEF runtime found at $found"
            [ "$mode" = skip ] || check_cef_libraries
            return 0
        fi
        case $mode in
            skip)
                ok "CEF runtime found at $found"
                return 0
                ;;
            install)
                want_cef=1
                ;;
            auto)
                if [ "$auto_yes" -eq 1 ]; then
                    want_cef=1
                elif is_interactive; then
                    if confirm_yes "Update CEF runtime at $found?"; then
                        want_cef=1
                    fi
                else
                    ok "CEF runtime found at $found (pass --with-cef to update)"
                    check_cef_libraries
                    return 0
                fi
                ;;
        esac
        if [ "$want_cef" -eq 0 ]; then
            ok "CEF runtime found at $found"
            check_cef_libraries
            return 0
        fi
        if ! install_cef_tarball "$work_dir"; then
            warn "CEF was not updated; keeping existing runtime at $found."
        fi
        check_cef_libraries
        return 0
    fi
    case $mode in
        skip)
            say "Skipping CEF browser runtime (--no-cef)"
            return 0
            ;;
        install)
            want_cef=1
            ;;
        auto)
            if [ "$auto_yes" -eq 1 ]; then
                want_cef=1
            elif is_interactive; then
                if confirm_yes "Install CEF runtime for the built-in browser (C-x w)?"; then
                    want_cef=1
                fi
            else
                say "Skipping CEF browser runtime (non-interactive; pass --with-cef to install)"
                return 0
            fi
            ;;
    esac
    [ "$want_cef" -eq 1 ] || { say "Skipping CEF browser runtime"; return 0; }
    if [ -z "${ROMACS_CEF_URL:-}" ] && [ "$distro_family" = arch ] &&
       command -v pacman >/dev/null 2>&1 && pacman -Si cef >/dev/null 2>&1; then
        if can_run_as_root && confirm_no "Run '$(install_command arch cef)'?"; then
            if pacman_install cef; then
                ok "CEF runtime installed via pacman"
                check_cef_libraries
                return 0
            fi
            warn "pacman could not install cef; falling back to user-local CEF runtime."
        fi
    fi
    if ! install_cef_tarball "$work_dir"; then
        warn "CEF was not installed; the built-in browser needs it."
        return 0
    fi
    check_cef_libraries
}

# True when a Vulkan driver other than Mesa's CPU one (lavapipe) is installed.
# Installed, not usable: an X220's Sandy Bridge has intel_icd.json and no
# Vulkan device but llvmpipe.
gpu_vulkan_driver() {
    local icd
    if [ -n "${ROMACS_VULKAN_ICD_DIR:-}" ]; then
        for icd in "$ROMACS_VULKAN_ICD_DIR"/*.json; do
            [ -e "$icd" ] || continue
            case ${icd##*/} in lvp_icd.*) ;; *) return 0 ;; esac
        done
        return 1
    fi
    for icd in /usr/share/vulkan/icd.d/*.json /etc/vulkan/icd.d/*.json; do
        [ -e "$icd" ] || continue
        case ${icd##*/} in lvp_icd.*) ;; *) return 0 ;; esac
    done
    return 1
}

gpu_vulkan_advice() {
    case $1 in
        arch)     printf '%s\n' 'Arch: sudo pacman -S vulkan-radeon (AMD), vulkan-intel (Intel) or nvidia-utils (NVIDIA)' ;;
        debian)   printf '%s\n' 'Debian/Ubuntu: sudo apt-get install mesa-vulkan-drivers (AMD/Intel) or your NVIDIA driver package' ;;
        fedora)   printf '%s\n' 'Fedora/RHEL: sudo dnf install mesa-vulkan-drivers (AMD/Intel) or your NVIDIA driver package' ;;
        opensuse) printf '%s\n' 'openSUSE: sudo zypper install libvulkan_radeon (AMD), libvulkan_intel (Intel) or your NVIDIA driver package' ;;
        void)     printf '%s\n' 'Void: sudo xbps-install -S mesa-vulkan-radeon (AMD), mesa-vulkan-intel (Intel) or nvidia' ;;
        *)        printf '%s\n' 'install your GPU Vulkan driver (AMD: RADV, Intel: ANV, NVIDIA: proprietary driver)' ;;
    esac
}

print_summary() {
    say "System summary"
    printf '    %sPlatform:%s %s Linux (glibc %s)\n' "$c_bold" "$c_reset" "$arch" "$detected_glibc"
    printf '    %sDistro:%s   %s\n' "$c_bold" "$c_reset" "$distro_name"
    if gpu_vulkan_driver; then
        printf '    %sGPU:%s      %s✓%s Vulkan GPU driver installed\n' "$c_bold" "$c_reset" "$c_green" "$c_reset"
    else
        printf '    %sGPU:%s      %s!%s no hardware Vulkan ICD found\n' "$c_bold" "$c_reset" "$c_yellow" "$c_reset"
    fi
    print_cef_summary
    printf '\n'
}

# The summary's line on the CEF runtime: found, out of date, or missing.
print_cef_summary() {
    local cef_found=''
    if cef_found=$(find_cef_runtime); then
        if cef_needs_update "$cef_found"; then
            printf '    %sBrowser:%s  %s•%s CEF runtime at %s (update available)\n' \
                "$c_bold" "$c_reset" "$c_cyan" "$c_reset" "$cef_found"
        else
            printf '    %sBrowser:%s  %s✓%s CEF runtime at %s\n' \
                "$c_bold" "$c_reset" "$c_green" "$c_reset" "$cef_found"
        fi
    else
        printf '    %sBrowser:%s  %s•%s CEF runtime not installed yet\n' "$c_bold" "$c_reset" "$c_cyan" "$c_reset"
    fi
}

bin_on_path() {
    case :$PATH: in *":$bin:"*) return 0 ;; *) return 1 ;; esac
}

# The line that puts ~/.local/bin on PATH for the user's login shell.
path_advice() {
    case ${SHELL##*/} in
        fish) printf '%s' "fish_add_path ~/.local/bin" ;;
        zsh)  printf '%s' "echo 'export PATH=\"\$HOME/.local/bin:\$PATH\"' >> ~/.zshrc" ;;
        *)    printf '%s' "echo 'export PATH=\"\$HOME/.local/bin:\$PATH\"' >> ~/.bashrc" ;;
    esac
}

report_session() {
    bin_on_path || warn "$(tilde "$bin") isn't on your PATH; add it with: $(path_advice)"
    [ -n "${WAYLAND_DISPLAY:-}${DISPLAY:-}" ] || warn "set WAYLAND_DISPLAY or DISPLAY to open a Romacs window."
    if ! gpu_vulkan_driver; then
        warn "no Vulkan driver for your GPU found; Romacs draws with OpenGL, or on the CPU, slowly. Install your GPU's ($(gpu_vulkan_advice "$distro_family"))."
    fi
}

print_cheatsheet() {
    local run=romacs
    bin_on_path || run=$(tilde "$launcher")
    printf '\n'
    ok "Romacs is ready. Start it from your app launcher, or run:"
    printf '\n    %s%s%s\n\n' "$c_bold" "$run" "$c_reset"
    printf '  %sThe first start prepares its startup image.%s\n' "$c_dim" "$c_reset"
    printf '  %sC-x w o%s   open a URL in the built-in browser\n' "$c_bold" "$c_reset"
    printf '  %sC-x C-a%s   open the Romacs agent\n' "$c_bold" "$c_reset"
}

# True when another architecture's Romacs installation exists in $opt.
other_arch_installed() {
    local candidate
    for candidate in "$opt"/romacs-*-linux; do
        [ -e "$candidate" ] || continue
        [ "$candidate" = "$prefix" ] && continue
        return 0
    done
    return 1
}

remove_desktop_files() {
    local dir path
    local -a dirs=("$data_home") files=()
    if [ "$data_home" != "$HOME/.local/share" ]; then dirs+=("$HOME/.local/share"); fi
    # Finish all comparisons before removing anything, so a failed read is retryable.
    for dir in "${dirs[@]}"; do
        for path in "$desktop_path" "$icon_path"; do
            if desktop_asset_is_ours "$dir/$path" "$path"; then files+=("$dir/$path"); fi
        done
    done
    if [ "${#files[@]}" -gt 0 ]; then rm -f -- "${files[@]}"; fi
    if command -v update-desktop-database >/dev/null 2>&1; then
        for dir in "${dirs[@]}"; do
            update-desktop-database -q "$dir/applications" 2>/dev/null || true
        done
    fi
}

uninstall() {
    lock_install
    local helper
    if ! link_is_ours romacs && [ ! -e "$prefix" ]; then
        if other_arch_installed || [ ! -f "$cef_dir/$cef_marker" ]; then
            ok "Romacs isn't installed in $(tilde "$opt"); nothing to remove."
            return 0
        fi
    fi
    if ! other_arch_installed; then
        remove_desktop_files
        # Only a CEF runtime this installer placed; never a hand-installed one.
        if [ -f "$cef_dir/$cef_marker" ]; then
            rm -rf -- "$cef_dir"
        fi
    fi
    for helper in romacs "${companions[@]}"; do
        if link_is_ours "$helper"; then rm -f -- "$bin/$helper"; fi
    done
    rm -rf -- "$prefix"
    ok 'Removed Romacs; your init and data stay where they were.'
}

cleanup() {
    restore_cef
    if rollback_release; then
        rm -rf -- "$staging"
    fi
    rm -rf -- "$work" "$cef_staging"
}

interrupted() {
    printf '\n' >&2
    warn "interrupted."
    exit 130
}

# ---- macOS ----------------------------------------------------------------
# Romacs.app in ~/Applications, and links to `romacs' and the companions in
# its bin/ in ~/.local/bin. The Linux steps above that a Mac runs (download,
# checksum, links, lock, rollback) run on the shims `init_macos' defines.

# The Mac's release and paths, and stand-ins for the GNU tools the shared
# steps run: flock (util-linux) on perl's flock(2), which holds as long as
# this shell keeps the descriptor; `mv -T' on BSD mv's -h; sha256sum, which
# macOS before 14 lacks, on shasum.
init_macos() {
    macos=1
    arch=$(uname -m)
    name=romacs-aarch64-macos
    prefix=$apps/Romacs.app
    release_bin=$prefix/Contents/Resources/bin
    integration=("$launcher")
    flock() {
        local wait=0
        case $1 in
            -n) shift ;;
            -w) wait=$2; shift 2 ;;
        esac
        perl -MFcntl=:flock -e '
            open(my $fd, ">&=", $ARGV[0]) or exit 2;
            my $end = time + $ARGV[1];
            until (flock($fd, LOCK_EX | LOCK_NB)) {
                exit 1 if time >= $end;
                select(undef, undef, undef, 0.2);
            }' "$1" "$wait"
    }
    mv() {
        if [ "${1:-}" != -T ]; then
            command mv "$@"
            return
        fi
        shift
        [ "${1:-}" != -- ] || shift
        if [ -d "$2" ] && [ ! -L "$2" ]; then
            printf 'mv: %s is a directory\n' "$2" >&2
            return 1
        fi
        command mv -h -- "$1" "$2"
    }
    if ! command -v sha256sum >/dev/null 2>&1; then
        sha256sum() { shasum -a 256 "$@"; }
    fi
    init_macos_cef
}

# The CEF runtime on a Mac: Spotify's macOS build of the pinned version, in
# the same directory and with the same marker as on Linux, and looked for
# where `romacs-browser-cef-path' looks. A runtime is CEF's framework, in
# the directory or in a distribution's Release/ (romacs-browser-proto's
# stage.rs); the installer keeps the framework and the license. The
# framework needs no library of the system's to be installed.
init_macos_cef() {
    default_cef_url=$default_cef_url_macos
    default_cef_sha256=$default_cef_sha256_macos
    cef_runtime_files="$cef_framework"
    cef_dir_valid() {
        [ -f "$1/$cef_framework/Resources/icudtl.dat" ] ||
            [ -f "$1/Release/$cef_framework/Resources/icudtl.dat" ]
    }
    take_cef() {
        local root=$1 ready=$2
        if [ -d "$root/Release/$cef_framework" ]; then
            mkdir -- "$ready" && mv -- "$root/Release/$cef_framework" "$ready/" || return 1
            if [ -f "$root/LICENSE.txt" ]; then
                mv -- "$root/LICENSE.txt" "$ready/" || return 1
            fi
        else
            mv -T -- "$root" "$ready" || return 1
        fi
    }
    check_cef_libraries() { :; }
}

# Refuse anything but Apple silicon (a Rosetta shell's uname says x86_64).
check_platform_macos() {
    [ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" = 1 ] ||
        die "releases for macOS are for Apple silicon; this Mac is $arch. See README.md to build from source."
}

check_tools_macos() {
    local tool
    for tool in curl tar gzip shasum mktemp perl cmp; do
        command -v "$tool" >/dev/null 2>&1 || die "the installer needs $tool, which this Mac lacks."
    done
}

# The Homebrew fontconfig and freetype romacs-vm-gui links, by the paths it
# links them by; asks to `brew install' them when one is missing.
install_libraries_macos() {
    local brew_opt=${ROMACS_HOMEBREW_OPT:-/opt/homebrew/opt} brew='' formula missing=''
    for formula in fontconfig/lib/libfontconfig.1.dylib freetype/lib/libfreetype.6.dylib; do
        [ -e "$brew_opt/$formula" ] || missing="$missing ${formula%%/*}"
    done
    [ -n "$missing" ] || return 0
    missing=${missing# }
    warn "Romacs needs Homebrew's $missing."
    if command -v brew >/dev/null 2>&1; then
        brew=$(command -v brew)
    elif [ -x /opt/homebrew/bin/brew ]; then
        brew=/opt/homebrew/bin/brew
    fi
    [ -n "$brew" ] || die "install Homebrew (https://brew.sh), run 'brew install $missing', then run this again."
    confirm_no "Run 'brew install $missing'?" || die "run 'brew install $missing', then run this again."
    # shellcheck disable=SC2086 # one word a formula
    "$brew" install $missing </dev/null || die "brew couldn't install $missing; run 'brew install $missing', then run this again."
    ok "Installed $missing with Homebrew"
}

# Refuse to replace a link, or an app, that this installer didn't put
# there: an app is ours while ~/.local/bin/romacs links into it.
check_app_macos() {
    local program
    for program in romacs "${companions[@]}"; do check_link "$program"; done
    if { [ -e "$prefix" ] || [ -L "$prefix" ]; } && { [ -L "$prefix" ] || ! link_is_ours romacs; }; then
        die "$(tilde "$prefix") already exists and isn't this installer's; move it and run this again."
    fi
}

# Replace the app with the one in archive $1 and link its programs, rolled
# back as on Linux (`rollback_release') until `release_committed'.
place_release_macos() {
    local i helper unpacked
    lock_install
    check_app_macos
    mkdir -p -- "$apps" "$bin"
    staging=$(mktemp -d "$apps/.romacs-new.XXXXXX")
    tar -xzf "$1" -C "$staging" || die "couldn't unpack the release; nothing was installed."
    unpacked=$staging/$name/Romacs.app
    [ -x "$unpacked/Contents/Resources/bin/romacs" ] ||
        die "the archive's Romacs.app holds no bin/romacs; nothing was installed."
    for helper in "${companions[@]}"; do
        if [ -x "$unpacked/Contents/Resources/bin/$helper" ] || link_is_ours "$helper"; then
            integration+=("$bin/$helper")
        fi
    done
    for i in "${!integration[@]}"; do
        if [ -e "${integration[i]}" ] || [ -L "${integration[i]}" ]; then
            cp -P -- "${integration[i]}" "$staging/saved.$i"
        fi
    done
    if [ -e "$prefix" ]; then mv -T -- "$prefix" "$staging/old"; fi
    placing=1
    mv -T -- "$unpacked" "$prefix" || die "couldn't place the new release."
    ln -sfn -- "$release_bin/romacs" "$launcher"
    for helper in "${companions[@]}"; do
        if [ -x "$release_bin/$helper" ]; then
            ln -sfn -- "$release_bin/$helper" "$bin/$helper"
        elif link_is_ours "$helper"; then
            rm -f -- "${bin:?}/${helper:?}"
        fi
    done
    release_committed=1
    ok "Installed to $(tilde "$prefix")"
}

print_summary_macos() {
    say "System summary"
    printf '    %sPlatform:%s Apple silicon macOS %s\n' "$c_bold" "$c_reset" "$(sw_vers -productVersion 2>/dev/null || echo '?')"
    printf '    %sGPU:%s      %s✓%s Metal\n' "$c_bold" "$c_reset" "$c_green" "$c_reset"
    print_cef_summary
    printf '\n'
}

print_cheatsheet_macos() {
    local run=romacs
    bin_on_path || run=$(tilde "$launcher")
    printf '\n'
    ok "Romacs is ready. Open it from Launchpad, Spotlight or $(tilde "$apps"), or run:"
    printf '\n    %s%s%s\n\n' "$c_bold" "$run" "$c_reset"
    printf '  %sStarted from Finder, it has the system PATH; set exec-path in your init.%s\n' "$c_dim" "$c_reset"
    printf '  %sC-x w o%s   open a URL in the built-in browser\n' "$c_bold" "$c_reset"
    printf '  %sC-x C-a%s   open the Romacs agent\n' "$c_bold" "$c_reset"
}

# Remove the app and the links to it, when ~/.local/bin/romacs says the
# app is this installer's, and the CEF runtime its marker says it placed;
# anything else stays.
uninstall_macos() {
    local helper
    lock_install
    if ! link_is_ours romacs && [ ! -f "$cef_dir/$cef_marker" ]; then
        if [ -e "$prefix" ] || [ -L "$prefix" ]; then
            ok "$(tilde "$prefix") isn't this installer's; nothing removed."
        else
            ok "Romacs isn't installed in $(tilde "$apps"); nothing to remove."
        fi
        return 0
    fi
    # Only a CEF runtime this installer placed; never a hand-installed one.
    if [ -f "$cef_dir/$cef_marker" ]; then
        rm -rf -- "${cef_dir:?}"
    fi
    if link_is_ours romacs; then
        for helper in romacs "${companions[@]}"; do
            if link_is_ours "$helper"; then rm -f -- "${bin:?}/${helper:?}"; fi
        done
        rm -rf -- "${prefix:?}"
    fi
    ok 'Removed Romacs; your init and data stay where they were.'
}

main_macos() {
    local do_uninstall=$1 cef_mode=$2
    if [ "$do_uninstall" -eq 1 ]; then
        uninstall_macos
        return 0
    fi
    if [ -n "${ROMACS_TTY:-}" ] && [ -r "$ROMACS_TTY" ]; then
        exec 9<"$ROMACS_TTY"
    fi
    check_platform_macos
    check_app_macos
    print_banner
    print_summary_macos
    check_tools_macos
    install_libraries_macos
    work=$(mktemp -d)
    fetch_release "$work"
    place_release_macos "$work/$name.tar.gz"
    setup_cef "$work" "$cef_mode"
    bin_on_path || warn "$(tilde "$bin") isn't on your PATH; add it with: $(path_advice)"
    print_cheatsheet_macos
}

main() {
    local cef_mode=auto do_uninstall=0
    trap cleanup EXIT
    trap interrupted INT TERM HUP
    while [ $# -gt 0 ]; do
        case $1 in
            --with-cef)   cef_mode=install ;;
            --no-cef)     cef_mode=skip ;;
            --yes | -y)   auto_yes=1 ;;
            --no-compile) ;;
            --uninstall)  do_uninstall=1 ;;
            --help | -h)  usage; return 0 ;;
            *)            init_style; die "unknown argument: $1" ;;
        esac
        shift
    done
    init_style
    init_platform
    if [ "$macos" -eq 1 ]; then
        main_macos "$do_uninstall" "$cef_mode"
        return 0
    fi
    if [ "$do_uninstall" -eq 1 ]; then
        uninstall
        return 0
    fi
    if [ -n "${ROMACS_TTY:-}" ] && [ -r "$ROMACS_TTY" ]; then
        exec 9<"$ROMACS_TTY"
    fi
    check_platform
    detect_distro
    local program
    for program in romacs "${companions[@]}"; do check_link "$program"; done
    print_banner
    print_summary
    check_tools
    install_libraries
    work=$(mktemp -d)
    fetch_release "$work"
    place_release "$work/$name.tar.gz"
    setup_cef "$work" "$cef_mode"
    report_session
    print_cheatsheet
}

main "$@"

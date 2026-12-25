#!/bin/sh
# Installs machine-lock on macOS and Linux, or updates it: the same call does both.
#
#   curl -fsSL https://github.com/mateusz28011/machine-lock/releases/latest/download/install.sh | sh
#
# MACHINE_LOCK_BIN      the folder for the program; otherwise where it is already, or ~/.local/bin
# MACHINE_LOCK_RELEASE  another place to take the packages from, an address or a folder
set -eu

say() { printf '%s\n' "$*"; }
fail() { say "machine-lock: $*" >&2; exit 1; }
has() { command -v "$1" >/dev/null 2>&1; }

# The last line calls this, so a download that is cut off does nothing.
main() {
    from="${MACHINE_LOCK_RELEASE:-https://github.com/mateusz28011/machine-lock/releases/latest/download}"
    package="machine-lock-$(target)"
    present="$(command -v machine-lock || true)"
    case "$present" in /*) ;; *) present= ;; esac
    folder="${MACHINE_LOCK_BIN:-}"
    if [ -z "$folder" ] && [ -n "$present" ]; then folder="$(dirname "$present")"; fi
    folder="${folder:-$HOME/.local/bin}"
    mkdir -p "$folder" 2>/dev/null || true
    if ! [ -d "$folder" ] || ! [ -w "$folder" ]; then
        fail "$folder is not yours to write to: call this with sudo, or name a folder in MACHINE_LOCK_BIN"
    fi

    work="$(mktemp -d)"
    trap 'rm -rf "$work" "$folder/.machine-lock.$$"' EXIT
    trap 'exit 1' HUP INT TERM
    fetch "$package.tar.gz"
    fetch SHA256SUMS
    (cd "$work" && grep " [ *]\{0,1\}$package.tar.gz\$" SHA256SUMS | check) ||
        fail "the package is not what the release says it is; nothing was installed"
    tar -xzf "$work/$package.tar.gz" -C "$work"

    new="$(version "$work/$package/machine-lock")"
    [ -n "$new" ] || fail "the program of the package does not run on this system"
    old="$(version "$folder/machine-lock")"
    if cmp -s "$work/$package/machine-lock" "$folder/machine-lock"; then
        say "$new is the newest, in $folder"
    else
        # In one step, and those that run it keep the old one.
        cp "$work/$package/machine-lock" "$folder/.machine-lock.$$"
        chmod 755 "$folder/.machine-lock.$$"
        mv -f "$folder/.machine-lock.$$" "$folder/machine-lock"
        if [ -n "$old" ]; then say "$new replaces ${old#machine-lock }, in $folder"; else say "$new is in $folder"; fi
    fi
    case ":$PATH:" in
        *":$folder:"*) ;;
        *) say "Add this to the profile of your shell:  export PATH=\"$folder:\$PATH\"" ;;
    esac
    if [ -z "$old" ]; then
        say "Then call \`machine-lock setup\`: it teaches Claude Code, Codex and Antigravity to use it."
    fi
}

target() {
    case "$(uname -s) $(uname -m)" in
        "Darwin arm64") echo aarch64-apple-darwin ;;
        "Darwin x86_64")
            # A shell for Intel on Apple silicon says x86_64.
            if [ "$(sysctl -n hw.optional.arm64 2>/dev/null)" = 1 ]; then echo aarch64-apple-darwin
            else echo x86_64-apple-darwin; fi ;;
        "Linux x86_64") echo x86_64-unknown-linux-musl ;;
        "Linux aarch64" | "Linux arm64") echo aarch64-unknown-linux-musl ;;
        *) fail "there is no package for $(uname -s) $(uname -m). On Windows use install.ps1; elsewhere:" \
                "cargo install --locked --git https://github.com/mateusz28011/machine-lock" ;;
    esac
}

fetch() {
    case "$from" in
        *://*) if has curl; then curl -fsSL --retry 3 -o "$work/$1" "$from/$1"; else wget -qO "$work/$1" "$from/$1"; fi ;;
        *) cp "$from/$1" "$work/$1" ;;
    esac || fail "cannot get $from/$1"
}

check() { if has sha256sum; then sha256sum -c -; else shasum -a 256 -c -; fi >/dev/null 2>&1; }

version() { "$1" --version 2>/dev/null || true; }

main

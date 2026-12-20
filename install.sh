#!/bin/sh
# Muster installer for macOS (Apple Silicon and Intel).
#
#   curl -fsSL https://raw.githubusercontent.com/igmrrf/muster/main/install.sh | sh
#   sh install.sh [--version X.Y.Z] [--prefix DIR] [--no-shell]
#
# Downloads the release tarball for this Mac, verifies its SHA-256 checksum, and installs:
#   PREFIX/bin/muster
#   PREFIX/share/man/man1/muster.1, PREFIX/share/man/man5/muster-keys.5
#   zsh, bash and fish completions under PREFIX/share
# PREFIX defaults to ~/.local; nothing outside it is written, and sudo is never used.
#
# Only the `muster` binary is installed. Unless --no-shell is given, the installer then runs
# `muster completions <your shell> --install`, which adds `alias mr=muster` and completions to
# your shell rc in a marked block - but only when `mr` is free. An existing `mr` (myrepos or any
# other command, alias or function) is never touched; you get copy-paste alternatives instead.
# Re-running the installer is safe: files are replaced and the rc block is written once.
#
# Environment (all optional): MUSTER_VERSION, MUSTER_PREFIX, MUSTER_NO_SHELL=1, and
# MUSTER_DOWNLOAD_URL (a directory URL holding the tarball and its .sha256 file, for mirrors and
# local testing; file:// and http:// are accepted only there).

set -eu

# GitHub owner/repo that hosts the releases (rename here only).
MUSTER_REPO="igmrrf/muster"

say() {
    printf 'muster-install: %s\n' "$*"
}

die() {
    printf 'muster-install: error: %s\n' "$*" >&2
    exit 1
}

usage() {
    cat <<EOF
Install Muster from a GitHub release (https://github.com/$MUSTER_REPO).

Usage: install.sh [options]

Options:
  --version X.Y.Z   install this release (default: the latest)
  --prefix DIR      install under DIR (default: \$HOME/.local)
  --no-shell        do not touch shell rc files (no mr alias, no completion block)
  -h, --help        show this help
EOF
}

version="${MUSTER_VERSION:-}"
prefix="${MUSTER_PREFIX:-}"
no_shell="${MUSTER_NO_SHELL:-0}"
base_url="${MUSTER_DOWNLOAD_URL:-}"

while [ $# -gt 0 ]; do
    case "$1" in
        --version)
            [ $# -ge 2 ] || die "--version needs a value"
            version="$2"
            shift 2
            ;;
        --version=*)
            version="${1#*=}"
            shift
            ;;
        --prefix)
            [ $# -ge 2 ] || die "--prefix needs a value"
            prefix="$2"
            shift 2
            ;;
        --prefix=*)
            prefix="${1#*=}"
            shift
            ;;
        --no-shell)
            no_shell=1
            shift
            ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            die "unknown option: $1 (see --help)"
            ;;
    esac
done

if [ -z "$prefix" ]; then
    [ -n "${HOME:-}" ] || die "HOME is not set; pass --prefix DIR"
    prefix="$HOME/.local"
fi
case "$prefix" in
    /*) ;;
    *) die "--prefix must be an absolute path (got: $prefix)" ;;
esac

os="$(uname -s)"
[ "$os" = "Darwin" ] || die "prebuilt binaries are macOS only (this is $os). Build from source instead: cargo install --git https://github.com/$MUSTER_REPO muster-cli"

# MUSTER_TARGET overrides detection (testing the Intel path on Apple Silicon, or Rosetta).
target="${MUSTER_TARGET:-}"
if [ -z "$target" ]; then
    case "$(uname -m)" in
        arm64 | aarch64) target="aarch64-apple-darwin" ;;
        x86_64) target="x86_64-apple-darwin" ;;
        *) die "unsupported CPU architecture: $(uname -m)" ;;
    esac
fi
case "$target" in
    aarch64-apple-darwin | x86_64-apple-darwin) ;;
    *) die "unsupported target: $target" ;;
esac

for tool in curl tar; do
    command -v "$tool" >/dev/null 2>&1 || die "$tool is required but was not found in PATH"
done
if command -v shasum >/dev/null 2>&1; then
    sha256() { shasum -a 256 "$1" | awk '{print $1}'; }
elif command -v sha256sum >/dev/null 2>&1; then
    sha256() { sha256sum "$1" | awk '{print $1}'; }
else
    die "shasum (or sha256sum) is required to verify the download"
fi

# Release URLs are https only; a MUSTER_DOWNLOAD_URL mirror may also be http:// or file://.
if [ -n "$base_url" ]; then
    protos="=https,http,file"
else
    protos="=https"
fi

version="${version#v}"
if [ -z "$version" ]; then
    [ -z "$base_url" ] || die "MUSTER_DOWNLOAD_URL needs an explicit --version"
    say "looking up the latest release of $MUSTER_REPO"
    latest="$(curl --proto "$protos" -fsSLI -o /dev/null -w '%{url_effective}' \
        "https://github.com/$MUSTER_REPO/releases/latest")" ||
        die "could not look up the latest release; pass --version X.Y.Z"
    version="${latest##*/}"
    version="${version#v}"
fi
case "$version" in
    "" | *[!0-9A-Za-z.-]*) die "invalid version: '$version'" ;;
esac

stem="muster-$version-$target"
tarball="$stem.tar.gz"
[ -n "$base_url" ] || base_url="https://github.com/$MUSTER_REPO/releases/download/v$version"
base_url="${base_url%/}"

tmp="$(mktemp -d "${TMPDIR:-/tmp}/muster-install.XXXXXX")" || die "could not create a temp dir"
cleanup() { rm -rf "$tmp"; }
trap cleanup EXIT
trap 'cleanup; exit 130' INT
trap 'cleanup; exit 143' TERM

fetch() {
    rm -f "$2"
    curl --proto "$protos" -fsSL --retry 2 -o "$2" "$1" || die "download failed: $1"
    # Some curl versions exit 0 after --retry gives up on a file:// URL: check the result too.
    [ -s "$2" ] || die "download failed: $1"
}

say "downloading $tarball"
fetch "$base_url/$tarball" "$tmp/$tarball"
fetch "$base_url/$tarball.sha256" "$tmp/$tarball.sha256"

expected="$(awk 'NR == 1 {print $1}' "$tmp/$tarball.sha256")"
case "$expected" in
    *[!0-9a-f]* | "") die "$tarball.sha256 does not contain a SHA-256 checksum" ;;
esac
[ "${#expected}" -eq 64 ] || die "$tarball.sha256 does not contain a SHA-256 checksum"
actual="$(sha256 "$tmp/$tarball")"
if [ "$expected" != "$actual" ]; then
    die "checksum mismatch for $tarball (expected $expected, got $actual); nothing was installed"
fi
say "checksum verified ($actual)"

# Every entry must live under the archive's top-level directory (no absolute or ../ paths).
tar -tzf "$tmp/$tarball" >"$tmp/list" || die "$tarball is not a valid gzip tarball"
while IFS= read -r entry; do
    case "$entry" in
        "$stem" | "$stem/" | "$stem/"*) ;;
        *) die "unexpected entry in $tarball: $entry" ;;
    esac
    case "$entry" in
        *../* | *"/.." ) die "unsafe path in $tarball: $entry" ;;
    esac
done <"$tmp/list"
tar -xzf "$tmp/$tarball" -C "$tmp" || die "could not extract $tarball"
src="$tmp/$stem"

# source-in-archive:destination-under-prefix:mode
files="bin/muster:bin/muster:755
share/man/man1/muster.1:share/man/man1/muster.1:644
share/man/man5/muster-keys.5:share/man/man5/muster-keys.5:644
share/zsh/site-functions/_muster:share/zsh/site-functions/_muster:644
share/bash-completion/completions/muster:share/bash-completion/completions/muster:644
share/fish/vendor_completions.d/muster.fish:share/fish/vendor_completions.d/muster.fish:644"

while IFS=: read -r from _ _; do
    [ -f "$src/$from" ] || die "$tarball is missing $from"
done <<EOF
$files
EOF

# Run the new binary before anything is installed (wrong architecture, damaged download).
installed="$("$src/bin/muster" --version 2>/dev/null)" ||
    die "the downloaded muster ($target) does not run on this Mac; nothing was installed"

while IFS=: read -r from to mode; do
    dest="$prefix/$to"
    mkdir -p "$(dirname "$dest")" || die "cannot create $(dirname "$dest")"
    # Copy then rename, so a running muster is never left with a half-written binary.
    if ! { cp "$src/$from" "$dest.tmp.$$" && chmod "$mode" "$dest.tmp.$$" && mv -f "$dest.tmp.$$" "$dest"; }; then
        rm -f "$dest.tmp.$$"
        die "cannot write $dest"
    fi
done <<EOF
$files
EOF

say "installed $installed to $prefix/bin/muster (man pages and completions under $prefix/share)"

case ":${PATH:-}:" in
    *":$prefix/bin:"*) ;;
    *) say "note: $prefix/bin is not on your PATH; add it, for example: export PATH=\"$prefix/bin:\$PATH\"" ;;
esac
case "$prefix" in
    "${HOME:-/nonexistent}/.local")
        say "man pages: add $prefix/share/man to MANPATH if 'man muster' does not find them" ;;
esac

if [ "$no_shell" = "1" ]; then
    say "shell setup skipped (--no-shell). Later: muster completions <zsh|bash|fish> --install"
    exit 0
fi

shell_name="$(basename "${SHELL:-}")"
case "$shell_name" in
    zsh | bash | fish)
        say "configuring $shell_name (mr alias only if mr is free; existing mr is left alone)"
        "$prefix/bin/muster" completions "$shell_name" --install ||
            say "warning: shell setup failed; run '$prefix/bin/muster completions $shell_name --install' later"
        ;;
    *)
        say "unknown shell '${SHELL:-}': run 'muster completions <zsh|bash|fish> --install' to add completions and the mr alias"
        ;;
esac

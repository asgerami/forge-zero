#!/bin/sh
# Forge Zero installer — no Rust needed.
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/asgerami/forge-zero/main/install.sh | sh
#   sh install.sh
#   sh install.sh --from-file ./forge-linux-x86_64.tar.gz
#   FORGE_INSTALL_FROM_FILE=./forge-linux-x86_64.tar.gz sh install.sh
#   FORGE_INSTALL_DIR="$HOME/bin" sh install.sh
#
# Detects Linux/macOS + x86_64/arm64, downloads the matching release
# asset from GitHub Releases (latest tag, falling back to v0.5.0 if the
# API is unreachable), and installs `forge` to $HOME/.local/bin.
# No sudo, no writes outside the install dir and a temp dir.
# POSIX sh only — no bashisms. Tested with `sh -n install.sh`.
set -eu

REPO="asgerami/forge-zero"
FALLBACK_TAG="v0.5.0"
INSTALL_DIR="${FORGE_INSTALL_DIR:-$HOME/.local/bin}"
FROM_FILE="${FORGE_INSTALL_FROM_FILE:-}"
TAG=""

usage() {
    echo "Usage: sh install.sh [--from-file <tar.gz>] [--install-dir <dir>] [--help]"
    echo "  --from-file <tar.gz>   install from a local release tarball instead of downloading"
    echo "  --install-dir <dir>    install to <dir> instead of \$HOME/.local/bin"
    echo "Env: FORGE_INSTALL_FROM_FILE, FORGE_INSTALL_DIR, FORGE_TAG"
}

while [ $# -gt 0 ]; do
    case "$1" in
        --from-file)
            [ $# -ge 2 ] || { echo "install.sh: --from-file needs a path" >&2; exit 2; }
            FROM_FILE="$2"; shift 2 ;;
        --install-dir)
            [ $# -ge 2 ] || { echo "install.sh: --install-dir needs a path" >&2; exit 2; }
            INSTALL_DIR="$2"; shift 2 ;;
        --help|-h)
            usage; exit 0 ;;
        *)
            echo "install.sh: unknown argument: $1" >&2; usage >&2; exit 2 ;;
    esac
done

need_cmd() {
    if ! command -v "$1" >/dev/null 2>&1; then
        echo "install.sh: missing required command: $1" >&2
        echo "install.sh: please install $1 and try again" >&2
        exit 1
    fi
}

need_cmd uname
need_cmd tar
need_cmd mktemp

# --- detect platform -------------------------------------------------------
OS="$(uname -s)"
case "$OS" in
    Linux)  ASSET_OS="linux" ;;
    Darwin) ASSET_OS="macos" ;;
    *) echo "install.sh: unsupported OS: $OS (Linux and macOS only; Windows: download forge-windows-x86_64.zip from GitHub Releases)" >&2; exit 1 ;;
esac

ARCH="$(uname -m)"
case "$ARCH" in
    x86_64|amd64) ASSET_ARCH="x86_64" ;;
    arm64|aarch64) ASSET_ARCH="arm64" ;;
    *) echo "install.sh: unsupported architecture: $ARCH" >&2; exit 1 ;;
esac

ASSET="forge-${ASSET_OS}-${ASSET_ARCH}.tar.gz"

# --- obtain the tarball ----------------------------------------------------
TMPDIR="$(mktemp -d)"
trap 'rm -rf "$TMPDIR"' EXIT INT TERM
TARBALL="$TMPDIR/$ASSET"

if [ -n "$FROM_FILE" ]; then
    [ -f "$FROM_FILE" ] || { echo "install.sh: file not found: $FROM_FILE" >&2; exit 1; }
    cp "$FROM_FILE" "$TARBALL"
    echo "install.sh: installing from local file: $FROM_FILE"
else
    # Download tool: prefer curl, fall back to wget.
    if command -v curl >/dev/null 2>&1; then
        DL="curl -fsSL"
    elif command -v wget >/dev/null 2>&1; then
        DL="wget -qO-"
    else
        echo "install.sh: missing required command: curl (or wget)" >&2
        echo "install.sh: please install curl and try again" >&2
        exit 1
    fi

    # Latest tag from the GitHub Releases API; fall back if it fails.
    TAG="${FORGE_TAG:-}"
    if [ -z "$TAG" ]; then
        if command -v curl >/dev/null 2>&1; then
            TAG="$(curl -fsSL "https://api.github.com/repos/$REPO/releases/latest" 2>/dev/null | grep '"tag_name"' | head -n 1 | sed 's/.*"tag_name": *"\([^"]*\)".*/\1/' || true)"
        else
            TAG="$(wget -qO- "https://api.github.com/repos/$REPO/releases/latest" 2>/dev/null | grep '"tag_name"' | head -n 1 | sed 's/.*"tag_name": *"\([^"]*\)".*/\1/' || true)"
        fi
    fi
    if [ -z "$TAG" ]; then
        echo "install.sh: could not query GitHub Releases API, falling back to $FALLBACK_TAG"
        TAG="$FALLBACK_TAG"
    fi
    echo "install.sh: downloading $ASSET ($TAG) ..."
    URL="https://github.com/$REPO/releases/download/$TAG/$ASSET"
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL "$URL" -o "$TARBALL" || { echo "install.sh: download failed: $URL" >&2; echo "install.sh: check the tag exists and has an asset named $ASSET (see https://github.com/$REPO/releases)" >&2; exit 1; }
    else
        wget -q "$URL" -O "$TARBALL" || { echo "install.sh: download failed: $URL" >&2; exit 1; }
    fi
fi

# --- verify and install ----------------------------------------------------
if ! tar tzf "$TARBALL" >/dev/null 2>&1; then
    echo "install.sh: not a valid gzip tarball: $TARBALL" >&2; exit 1
fi
if ! tar tzf "$TARBALL" | grep -qx "forge"; then
    echo "install.sh: tarball does not contain a forge binary at its top level" >&2
    echo "install.sh: contents:" >&2; tar tzf "$TARBALL" >&2; exit 1
fi

mkdir -p "$TMPDIR/extract"
tar xzf "$TARBALL" -C "$TMPDIR/extract"
[ -x "$TMPDIR/extract/forge" ] || { echo "install.sh: extracted forge is not executable" >&2; exit 1; }
"$TMPDIR/extract/forge" --version >/dev/null 2>&1 || { echo "install.sh: extracted forge did not run (--version failed)" >&2; exit 1; }

mkdir -p "$INSTALL_DIR"
cp "$TMPDIR/extract/forge" "$INSTALL_DIR/forge"
chmod +x "$INSTALL_DIR/forge"

echo "install.sh: installed forge to $INSTALL_DIR/forge"
"$INSTALL_DIR/forge" --version
case ":$PATH:" in
    *":$INSTALL_DIR:"*) ;;
    *) echo "install.sh: note: $INSTALL_DIR is not on your PATH; add it, e.g.:"; echo "  export PATH=\"$INSTALL_DIR:\$PATH\"" ;;
esac
echo "install.sh: try it: forge demo"
echo "install.sh: note: forge optimize / forge watch need rustc on PATH (install Rust to enable self-optimization); forge run, demo, bench, kv and serve work without it"

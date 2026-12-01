#!/bin/sh
# kndo installer. Downloads precompiled `kndo` and `kndo-mcp` release binaries,
# verifies SHA-256 checksums, and installs them — no Rust toolchain required.
# Safe to re-run: replaces existing binaries cleanly.
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/eulke/kndo/main/install.sh | sh
#
# Environment overrides:
#   KNDO_VERSION      pin a release tag (e.g. "v0.1.0"); default: latest release
#   KNDO_INSTALL_DIR  install directory; default: "$HOME/.local/bin"
#   KNDO_REPOSITORY   GitHub repository ("owner/name"); default: "eulke/kndo"
#   KNDO_BASE_URL     download archive & checksums.txt from a custom mirror / local HTTP server
#                     (requires KNDO_VERSION).
set -eu

REPO="${KNDO_REPOSITORY:-eulke/kndo}"
INSTALL_DIR="${KNDO_INSTALL_DIR:-$HOME/.local/bin}"

log() { printf '%s\n' "$*" >&2; }
die() { log "kndo: error: $*"; exit 1; }

need() {
    command -v "$1" >/dev/null 2>&1 || die "'$1' is required but not found on PATH"
}

need curl
need tar

detect_target() {
    os=$(uname -s)
    arch=$(uname -m)
    case "$os/$arch" in
        Linux/x86_64) echo "x86_64-unknown-linux-musl" ;;
        Linux/aarch64 | Linux/arm64) echo "aarch64-unknown-linux-musl" ;;
        Darwin/x86_64) echo "x86_64-apple-darwin" ;;
        Darwin/arm64) echo "aarch64-apple-darwin" ;;
        *)
            die "unsupported platform: $os/$arch (supported: Linux x86_64/aarch64, macOS x86_64/arm64)"
            ;;
    esac
}

TARGET=$(detect_target)

resolve_version() {
    if [ -n "${KNDO_VERSION:-}" ]; then
        case "$KNDO_VERSION" in
            v*) echo "$KNDO_VERSION" ;;
            *)  echo "v$KNDO_VERSION" ;;
        esac
        return
    fi
    curl -fsSL "https://api.github.com/repos/$REPO/releases/latest" \
        | grep '"tag_name":' \
        | sed -E 's/.*"tag_name": *"([^"]+)".*/\1/'
}

TAG=$(resolve_version)
[ -n "$TAG" ] || die "could not resolve a release version (network issue, or no releases published yet)"
VERSION="${TAG#v}"

ARCHIVE="kndo-${VERSION}-${TARGET}.tar.gz"
BASE_URL="${KNDO_BASE_URL:-https://github.com/$REPO/releases/download/$TAG}"

WORK_DIR=$(mktemp -d)
trap 'rm -rf "$WORK_DIR"' EXIT

log "kndo: downloading $ARCHIVE ($TAG, $TARGET)…"
curl -fsSL -o "$WORK_DIR/$ARCHIVE" "$BASE_URL/$ARCHIVE" \
    || die "download failed: $BASE_URL/$ARCHIVE"
curl -fsSL -o "$WORK_DIR/checksums.txt" "$BASE_URL/checksums.txt" \
    || die "download failed: $BASE_URL/checksums.txt"

verify_checksum() {
    expected=$(grep "  *${ARCHIVE}\$" "$WORK_DIR/checksums.txt" | awk '{print $1}')
    [ -n "$expected" ] || die "no checksum entry found for $ARCHIVE in checksums.txt"

    if command -v sha256sum >/dev/null 2>&1; then
        actual=$(sha256sum "$WORK_DIR/$ARCHIVE" | awk '{print $1}')
    elif command -v shasum >/dev/null 2>&1; then
        actual=$(shasum -a 256 "$WORK_DIR/$ARCHIVE" | awk '{print $1}')
    else
        die "neither 'sha256sum' nor 'shasum' found — cannot verify the download"
    fi

    [ "$expected" = "$actual" ] || die "checksum mismatch for $ARCHIVE — aborting, nothing installed (expected $expected, got $actual)"
}

verify_checksum
printf 'downloaded and verified: %s (%s)\n' "$ARCHIVE" "$TAG"

mkdir -p "$INSTALL_DIR"
tar -xzf "$WORK_DIR/$ARCHIVE" -C "$WORK_DIR" --strip-components=1
[ -f "$WORK_DIR/kndo" ] || die "$ARCHIVE did not contain a kndo binary"
cp "$WORK_DIR/kndo" "$INSTALL_DIR/kndo"
chmod +x "$INSTALL_DIR/kndo"

if [ -f "$WORK_DIR/kndo-mcp" ]; then
    cp "$WORK_DIR/kndo-mcp" "$INSTALL_DIR/kndo-mcp"
    chmod +x "$INSTALL_DIR/kndo-mcp"
    log "kndo: installed kndo and kndo-mcp to $INSTALL_DIR"
else
    log "kndo: installed kndo to $INSTALL_DIR/kndo"
fi

case ":$PATH:" in
    *":$INSTALL_DIR:"*) ;;
    *)
        log ""
        log "  $INSTALL_DIR is not on your PATH. Add this to your shell profile:"
        log ""
        log "    export PATH=\"$INSTALL_DIR:\$PATH\""
        log ""
        ;;
esac

"$INSTALL_DIR/kndo" --version 2>/dev/null || true
log ""
log "Run 'kndo init' or 'kndo check .' in any project to get started."

#!/bin/sh
# Yeehaw CLI installer
# Usage: curl -LsSf https://yeehaw.cool/install.sh | sh
#        curl -LsSf https://yeehaw.cool/install.sh | sh -s -- --window
#
# --window also installs Cowpoke for desktop (macOS), the app that draws
# your ranch, into ~/Applications. YEEHAW_WINDOW=1 does the same.

set -e

WITH_WINDOW="${YEEHAW_WINDOW:-0}"
for arg in "$@"; do
  case "$arg" in
    --window) WITH_WINDOW=1 ;;
    *) printf "\033[33mwarning:\033[0m ignoring unknown option %s\n" "$arg" >&2 ;;
  esac
done

REPO="Colmbus72/yeehaw"
BIN="yeehaw"
INSTALL_DIR="${YEEHAW_INSTALL_DIR:-$HOME/.local/bin}"

# ---- helpers ------------------------------------------------------------

err() { printf "\033[31merror:\033[0m %s\n" "$*" >&2; exit 1; }
info() { printf "\033[36m%s\033[0m %s\n" "::" "$*"; }
ok() { printf "\033[32m%s\033[0m %s\n" "✓" "$*"; }

have() { command -v "$1" >/dev/null 2>&1; }

# ---- detect target ------------------------------------------------------

kernel="$(uname -s)"
case "$kernel" in
  Darwin) os_slug="apple-darwin" ;;
  # musl, not gnu: the published Linux builds are statically linked so they run
  # on any glibc vintage. A gnu build refuses to start on a machine older than
  # the one that built it, which for a fleet of mixed-age boxes is the common
  # case, not the edge case.
  Linux)  os_slug="unknown-linux-musl" ;;
  *)      err "unsupported OS: $kernel (supported: macOS, Linux)" ;;
esac

machine="$(uname -m)"
# A terminal running under Rosetta reports x86_64 on Apple silicon; install
# the native build there anyway.
if [ "$kernel" = "Darwin" ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null)" = "1" ]; then
  machine="arm64"
fi
case "$machine" in
  arm64|aarch64) arch_slug="aarch64" ;;
  x86_64|amd64)  arch_slug="x86_64" ;;
  *)             err "unsupported arch: $machine (supported: x86_64, arm64)" ;;
esac

target="${arch_slug}-${os_slug}"
asset="${BIN}-${target}.tar.xz"
url="https://github.com/${REPO}/releases/latest/download/${asset}"

info "installing ${BIN} for ${target}"

# ---- download & extract -------------------------------------------------

have curl || err "curl is required"
have tar  || err "tar is required"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT INT HUP TERM

info "downloading ${url}"
if ! curl -fLSs -o "$tmp/$asset" "$url"; then
  err "download failed — the release may not exist yet, or your platform has no prebuilt binary"
fi

info "extracting"
tar -xf "$tmp/$asset" -C "$tmp" || err "extraction failed"

# tarball contains a single top-level directory named after the target
extracted_bin="$tmp/${BIN}-${target}/${BIN}"
[ -f "$extracted_bin" ] || err "binary not found in archive at expected path"

# ---- install ------------------------------------------------------------

mkdir -p "$INSTALL_DIR"
dest="$INSTALL_DIR/$BIN"

# Atomic replace via same-filesystem rename
staged="$INSTALL_DIR/.${BIN}.new"
cp "$extracted_bin" "$staged"
chmod +x "$staged"

# On macOS, run the new binary once *before* it takes the place of the old
# one. The first launch of a new binary waits on a malware scan; at the real
# path, everything that launches yeehaw in that moment (a running Yeehaw, other
# barns reaching in) queues up behind it, and on macOS 12 that pile-up has
# deadlocked the scanner until a reboot. At the staged path nothing else knows
# about it, so the scan runs alone, and the result carries over the rename.
if [ "$kernel" = "Darwin" ]; then
  info "letting macOS check the new binary"
  "$staged" window path >/dev/null 2>&1 </dev/null &
  check=$!
  waited=0
  while kill -0 "$check" 2>/dev/null && [ "$waited" -lt 60 ]; do
    sleep 1; waited=$((waited + 1))
  done
  if kill -0 "$check" 2>/dev/null; then
    kill "$check" 2>/dev/null || true
    rm -f "$staged"
    err "macOS is still checking the new binary after 60s, so the old one was left in place. Restart the Mac and run the installer again."
  fi
fi

mv -f "$staged" "$dest"

# Remove the quarantine flag if the tarball came from a browser download path.
# (curl-piped sh won't set it, but this covers manual download users too.)
if [ "$kernel" = "Darwin" ]; then
  xattr -d com.apple.quarantine "$dest" 2>/dev/null || true
fi

ok "installed ${BIN} → ${dest}"

# ---- PATH check ---------------------------------------------------------

case ":$PATH:" in
  *":$INSTALL_DIR:"*)
    ok "${INSTALL_DIR} is on your PATH"
    ;;
  *)
    printf "\n"
    printf "\033[33mNote:\033[0m %s is not on your PATH.\n" "$INSTALL_DIR"
    printf "  Add this to your shell rc file (e.g. ~/.zshrc or ~/.bashrc):\n\n"
    printf "    export PATH=\"%s:\$PATH\"\n\n" "$INSTALL_DIR"
    ;;
esac

# ---- Ranch window (macOS) ---------------------------------------------

if [ "$kernel" = "Darwin" ]; then
  if [ "$WITH_WINDOW" = "1" ]; then
    info "installing Cowpoke for desktop"
    "$dest" window install || err "Cowpoke didn't install; try again later with: yeehaw window install"
  else
    printf "\n"
    printf "Want Cowpoke for desktop too? Run \033[1m%s window install\033[0m\n" "$BIN"
  fi
elif [ "$WITH_WINDOW" = "1" ]; then
  printf "\033[33mNote:\033[0m Cowpoke for desktop is macOS-only for now; skipped.\n"
fi

printf "\n"
printf "Run \033[1m%s\033[0m to get started.\n" "$BIN"

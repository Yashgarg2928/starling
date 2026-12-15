#!/bin/sh
# Install Starling on macOS or Linux (Ubuntu, Debian, Amazon Linux, any AWS/VPS).
#
#   From this folder (builds from source):   sh scripts/install.sh
#   From a GitHub release (no compiler):     STARLING_REPO=<owner>/<repo> sh scripts/install.sh
#
# Puts `starling` in ~/.cargo/bin (source build) or ~/.local/bin (release download).
set -eu

say() { printf '%s\n' "$*"; }
die() { say "error: $*" >&2; exit 1; }

OS=$(uname -s)
ARCH=$(uname -m)
case "$ARCH" in
  x86_64|amd64) ARCH=x86_64 ;;
  arm64|aarch64) ARCH=arm64 ;;
  *) die "unsupported CPU: $ARCH" ;;
esac
case "$OS" in
  Darwin) PLAT=macos ;;
  Linux) PLAT=linux ;;
  *) die "unsupported OS: $OS (on Windows use scripts/install.ps1)" ;;
esac

if [ -n "${STARLING_REPO:-}" ]; then
  # ---- Download a prebuilt binary from the GitHub release.
  NAME="starling-$PLAT-$ARCH"
  URL="https://github.com/$STARLING_REPO/releases/latest/download/$NAME"
  DEST="$HOME/.local/bin"
  mkdir -p "$DEST"
  say "Downloading $URL"
  if command -v curl >/dev/null 2>&1; then curl -fL --proto '=https' -o "$DEST/starling.tmp" "$URL"
  else wget -O "$DEST/starling.tmp" "$URL"; fi
  chmod +x "$DEST/starling.tmp"
  mv "$DEST/starling.tmp" "$DEST/starling"
  BIN="$DEST/starling"
  case ":$PATH:" in *":$DEST:"*) ;; *) say "Add $DEST to your PATH (e.g. in ~/.profile): export PATH=\"$DEST:\$PATH\"" ;; esac
else
  # ---- Build from source.
  SRC=$(cd "$(dirname "$0")/.." && pwd)
  [ -f "$SRC/app/Cargo.toml" ] || die "run this from the Starling folder (couldn't find app/Cargo.toml)"

  if ! command -v cc >/dev/null 2>&1; then
    say "A C compiler is needed (for SQLite and crypto)."
    if [ "$PLAT" = macos ]; then
      die "install it with: xcode-select --install"
    elif command -v apt-get >/dev/null 2>&1; then
      say "Installing build-essential (asks for your sudo password)…"
      sudo apt-get update && sudo apt-get install -y build-essential
    elif command -v dnf >/dev/null 2>&1; then
      sudo dnf install -y gcc make
    elif command -v yum >/dev/null 2>&1; then
      sudo yum install -y gcc make
    else
      die "install gcc with your package manager, then re-run"
    fi
  fi

  if ! command -v cargo >/dev/null 2>&1; then
    [ -x "$HOME/.cargo/bin/cargo" ] || {
      say "Installing Rust (rustup, into ~/.cargo and ~/.rustup)…"
      curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
    }
    PATH="$HOME/.cargo/bin:$PATH"
  fi

  say "Building Starling (takes a few minutes the first time)…"
  cargo install --path "$SRC/app" --locked
  BIN="$HOME/.cargo/bin/starling"
fi

"$BIN" --version
say ""
say "Installed: $BIN"
say "Next:"
say "  starling init --name <device-name>"
say "  starling service install --now          # run in the background, start automatically"
if [ "$PLAT" = linux ]; then
  say "  sudo loginctl enable-linger \$USER     # servers: keep running after you log out / at boot"
fi
say "  starling join <ticket>                  # or \`starling invite\` on the first device"

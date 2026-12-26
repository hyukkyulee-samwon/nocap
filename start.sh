#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")" && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$HOME/.bun/bin:$HOME/.local/bin:/opt/homebrew/bin:$PATH"

echo "Building frontend..."
(
  cd web
  if command -v bun >/dev/null 2>&1; then
    install=(bun install --frozen-lockfile)
  else
    install=(npm install)
  fi
  # A failed or interrupted install can leave a fresh node_modules too, so only a finished one is marked.
  installed=node_modules/.nocap-installed
  if [[ ! -e $installed || bun.lock -nt $installed || package.json -nt $installed ]]; then
    "${install[@]}"
    touch "$installed"
  fi
  "${install[0]}" run build
)

TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
[[ "$TARGET_DIR" = /* ]] || TARGET_DIR="$ROOT/$TARGET_DIR"
BIN="$TARGET_DIR/${CARGO_BUILD_TARGET:+$CARGO_BUILD_TARGET/}release/nocap"

echo "Building Rust release binary (up-to-date check)..."
cargo build --release --locked --bin nocap

PORT="${NOCAP_PORT:-4747}"
echo "Starting nocap on http://127.0.0.1:${PORT} ..."
exec "$BIN"

#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")" && pwd)"
cd "$ROOT"
export PATH="/opt/homebrew/bin:$HOME/.local/bin:$HOME/.cargo/bin:$HOME/.bun/bin:$PATH"

if [ ! -f "web/dist/index.html" ]; then
  echo "Building frontend..."
  if command -v bun >/dev/null 2>&1; then
    (cd web && bun run build)
  else
    (cd web && npm run build)
  fi
fi

TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
[[ "$TARGET_DIR" = /* ]] || TARGET_DIR="$ROOT/$TARGET_DIR"
BIN="$TARGET_DIR/${CARGO_BUILD_TARGET:+$CARGO_BUILD_TARGET/}release/nocap"

if [ ! -x "$BIN" ]; then
  echo "Building Rust release binary..."
  cargo build --release
fi

PORT="${NOCAP_PORT:-4747}"
echo "Starting nocap on http://127.0.0.1:${PORT} ..."
exec "$BIN"

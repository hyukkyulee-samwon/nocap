#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
export PATH="$HOME/.cargo/bin:$HOME/.bun/bin:$PATH"

if [ ! -d "web/dist" ]; then
  echo "Building frontend..."
  (cd web && bun run build)
fi

if [ ! -f "target/release/token-radar" ]; then
  echo "Building Rust release binary..."
  cargo build --release
fi

echo "Starting TokenRadar on http://127.0.0.1:4747 ..."
exec ./target/release/token-radar

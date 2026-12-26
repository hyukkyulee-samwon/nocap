#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
root="$(mktemp -d "${CARGO_TARGET_DIR:-$PWD}/start-web.XXXXXXXX")"
trap 'rm -rf "$root"' EXIT
export HOME="$root" PATH=/usr/bin:/bin CARGO_TARGET_DIR="$root/target" NOCAP_PORT=18080
unset CARGO_BUILD_TARGET
mkdir -p "$root/.local/bin" "$root/web" "$root/target/release"
# Keep a Homebrew Bun installation out of the npm case.
sed 's|:/opt/homebrew/bin:|:|' start.sh > "$root/start.sh"
cd "$root"
touch web/bun.lock web/package.json
cat > .local/bin/stub <<'EOF'
#!/bin/bash
echo "${0##*/}${*:+ $*}" >> "$HOME/calls"
if [[ "$1" = install ]]; then
  # Bun creates the folder before a download can fail.
  mkdir -p node_modules
  [[ -z "${FAIL_INSTALL:-}" ]] || exit 23
fi
EOF
chmod +x .local/bin/stub
ln -s stub .local/bin/cargo
ln -s "$root/.local/bin/stub" target/release/nocap

for manager in bun npm; do
  ln -s stub ".local/bin/$manager"
  install="$manager install"
  if [[ "$manager" = bun ]]; then install="$install --frozen-lockfile"; fi
  for stale in missing bun.lock package.json; do
    if [[ "$stale" = missing ]]; then
      rm -rf web/node_modules
    else
      touch -t 200001010000 web/bun.lock web/package.json
      touch -t 200201010000 web/node_modules/.nocap-installed
      touch "web/$stale"
    fi
    > calls
    bash start.sh > /dev/null
    bash start.sh > /dev/null
    diff -u - calls <<EOF
$install
$manager run build
cargo build --release --locked --bin nocap
nocap
$manager run build
cargo build --release --locked --bin nocap
nocap
EOF
  done
  rm -rf web/node_modules
  for attempt in 1 2; do
    > calls
    result=0
    FAIL_INSTALL=1 bash start.sh > /dev/null || result=$?
    [[ $result = 23 && "$(cat calls)" = "$install" ]]
  done
  unlink ".local/bin/$manager"
done

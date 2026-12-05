#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP="$ROOT/nocap.app"
export PATH="$HOME/.cargo/bin:$HOME/.bun/bin:$PATH"

# Exercise packaging against a disposable project with synthetic build/signing tools.
if [[ "${1:-}" == --self-test ]]; then
  fixture="$(mktemp -d)"
  trap 'rm -rf "$fixture"' EXIT
  mkdir -p "$fixture"/{macos,web/dist,target/release,nocap.app}
  cp "$ROOT/macos/build-app.sh" "$fixture/macos/"
  touch "$fixture/target/release/nocap" "$fixture/nocap.app/original"
  echo 'version = "0.0.1"' > "$fixture/Cargo.toml"
  bun() { :; }
  cargo() { :; }
  security() { return 1; }
  swiftc() {
    [[ "$1" == -target && "$2" == "$(uname -m)-apple-macos13.0" ]] || return 1
    [[ "$fail_step" != compile ]] || return 1
    touch "${!#}"
  }
  codesign() {
    case "$*" in
      "--force --deep --sign - "*) [[ "$fail_step" != sign ]] ;;
      "--verify --deep --strict "*) [[ "$fail_step" != verify ]] ;;
      *) return 1 ;;
    esac
  }
  export -f bun cargo security swiftc codesign
  export NOCAP_CODESIGN_ID="" fail_step
  for fail_step in compile sign verify; do
    if bash "$fixture/macos/build-app.sh"; then exit 1; fi
    [[ -f "$fixture/nocap.app/original" ]]
  done
  fail_step=none
  bash "$fixture/macos/build-app.sh"
  [[ -f "$fixture/nocap.app/Contents/MacOS/nocap" && ! -e "$fixture/nocap.app/original" ]]
  exit 0
fi

echo "[1/3] Building web frontend..."
(cd "$ROOT/web" && bun run build)

echo "[2/3] Building Rust release binary..."
(cd "$ROOT" && cargo build --release)

echo "[3/3] Packaging nocap.app (native macOS Menu Bar + App Window)..."
STAGING="$(mktemp -d "${APP}.staging.XXXXXXXX")"
trap 'rm -rf "$STAGING"' EXIT
STAGED_APP="$STAGING/nocap.app"
mkdir -p "$STAGED_APP/Contents/MacOS" "$STAGED_APP/Contents/Resources/web"

cp "$ROOT/target/release/nocap" "$STAGED_APP/Contents/Resources/nocap-server"
cp -R "$ROOT/web/dist" "$STAGED_APP/Contents/Resources/web/dist"
if [ -f "$ROOT/macos/AppIcon.icns" ]; then
  cp "$ROOT/macos/AppIcon.icns" "$STAGED_APP/Contents/Resources/AppIcon.icns"
fi

swiftc \
  -target "$(uname -m)-apple-macos13.0" -O \
  -framework AppKit \
  -framework SwiftUI \
  -framework UserNotifications \
  -framework WebKit \
  "$ROOT/macos/NocapApp.swift" \
  -o "$STAGED_APP/Contents/MacOS/nocap"

APP_VERSION="$(awk -F'"' '/^version =/ {print $2; exit}' "$ROOT/Cargo.toml")"
APP_VERSION="${APP_VERSION:-1.0.0}"

cat > "$STAGED_APP/Contents/Info.plist" << EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>nocap</string>
  <key>CFBundleDisplayName</key>
  <string>nocap</string>
  <key>CFBundleIdentifier</key>
  <string>local.nocap.app</string>
  <key>CFBundleVersion</key>
  <string>${APP_VERSION}</string>
  <key>CFBundleShortVersionString</key>
  <string>${APP_VERSION}</string>
  <key>CFBundleExecutable</key>
  <string>nocap</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSAppleEventsUsageDescription</key>
  <string>nocap uses Apple Events to focus AI desktop apps and paste drafted prompts when you press Enter in Unified Sessions.</string>
  <key>NSAppTransportSecurity</key>
  <dict>
    <key>NSAllowsLocalNetworking</key>
    <true/>
  </dict>
</dict>
</plist>
EOF

# Sign with a stable local Apple Development identity if available so macOS Accessibility
# trust persists across rebuilds; fall back to ad-hoc signing otherwise.
SIGN_ID="${NOCAP_CODESIGN_ID:-}"
if [ -z "$SIGN_ID" ]; then
  SIGN_ID="$(security find-identity -v -p codesigning 2>/dev/null | awk '/Apple Development:/ && !found {print $2; found=1}' || true)"
fi
codesign --force --deep --sign "${SIGN_ID:--}" "$STAGED_APP"
codesign --verify --deep --strict "$STAGED_APP"

# macOS can atomically exchange two nonempty directories on the same volume.
# After the swap the EXIT trap removes the old bundle from the staging directory.
swift - "$STAGED_APP" "$APP" <<'SWIFT'
import Darwin
let source = CommandLine.arguments[1]
let destination = CommandLine.arguments[2]
if renamex_np(source, destination, UInt32(RENAME_SWAP)) != 0 {
    guard errno == ENOENT, renamex_np(source, destination, UInt32(RENAME_EXCL)) == 0 else {
        perror("Installing nocap.app")
        exit(1)
    }
}
SWIFT

echo "Done! Built: $APP"

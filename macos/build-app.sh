#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP="$ROOT/nocap.app"
export PATH="/opt/homebrew/bin:$HOME/.cargo/bin:$HOME/.bun/bin:$PATH"

# Exercise packaging against a disposable project with synthetic build/signing tools.
if [[ "${1:-}" == --self-test ]]; then
  fixture="$(mktemp -d)"
  trap 'rm -rf "$fixture"' EXIT
  mkdir -p "$fixture"/{macos,web/dist,target/release,nocap.app}
  cp "$ROOT/macos/build-app.sh" "$fixture/macos/"
  touch "$fixture/target/release/nocap" "$fixture/nocap.app/original"
  echo 'version = "0.0.1"' > "$fixture/Cargo.toml"
  bun() { :; }
  cargo() { [[ "$1 $2 $3" == "build --release --locked" ]] || return 1; }
  osascript_marker="$fixture/osascript.called"
  osascript() {
    touch "$osascript_marker"
    return 0
  }
  security() { return 1; }
  swiftc() {
    [[ "$1" == -target && "$2" == "$(uname -m)-apple-macos13.0" ]] || return 1
    [[ " $* " == *" -framework Speech "* && " $* " == *" -framework AVFoundation "* ]] || return 1
    [[ " $* " == *" -framework Network "* ]] || return 1
    [[ "$fail_step" != compile ]] || return 1
    touch "${!#}"
  }
  codesign() {
    case "$1 $2" in
      "--force --sign")
        [[ $# == 4 && "$3" == - && "$4" == */Contents/Resources/nocap-server && "$fail_step" != server-sign ]] || return 1
        touch "$4.signed" ;;
      "--force --entitlements")
        [[ $# == 6 && "$4" == --sign && "$5" == - && -f "$6/Contents/Resources/nocap-server.signed" && "$fail_step" != sign ]] || return 1
        [[ "$(plutil -convert json -o - "$3")" == '{"com.apple.security.device.audio-input":true}' ]] || return 1
        touch "$6/signed" ;;
      "--verify --deep") [[ $# == 4 && "$3" == --strict && -f "$4/signed" && "$fail_step" != verify ]] ;;
      *) return 1 ;;
    esac
  }
  export -f bun cargo osascript security swiftc codesign
  export CARGO_TARGET_DIR="$fixture/target" NOCAP_CODESIGN_ID="" NOCAP_SKIP_APPLICATIONS_SYNC=1 fail_step osascript_marker
  unset CARGO_BUILD_TARGET
  for fail_step in compile server-sign sign verify; do
    if bash "$fixture/macos/build-app.sh"; then exit 1; fi
    [[ -f "$fixture/nocap.app/original" ]]
  done
  cat > "$fixture/Cargo.toml" <<'TOML'
[workspace.package]
version = "2.4.6"
edition = "2024"
rust-version = "1.101.0"

[workspace.dependencies]
other = { version = "9.9.9" }

[package]
name = "nocap"
version.workspace = true
TOML
  fail_step=none
  bash "$fixture/macos/build-app.sh"
  [[ -f "$fixture/nocap.app/Contents/MacOS/nocap" && ! -e "$fixture/nocap.app/original" && ! -e "$osascript_marker" ]]
  [[ "$(plutil -extract CFBundleShortVersionString raw -o - "$fixture/nocap.app/Contents/Info.plist")" == "2.4.6" ]]
  exit 0
fi

echo "[1/3] Building web frontend..."
if command -v bun >/dev/null 2>&1; then
  (cd "$ROOT/web" && bun run build)
else
  (cd "$ROOT/web" && npm run build)
fi

echo "[2/3] Building Rust release binary..."
(cd "$ROOT" && cargo build --release --locked)

echo "[3/3] Packaging nocap.app (native macOS Menu Bar + App Window)..."
STAGING="$(mktemp -d "${APP}.staging.XXXXXXXX")"
trap 'rm -rf "$STAGING"' EXIT
STAGED_APP="$STAGING/nocap.app"
mkdir -p "$STAGED_APP/Contents/MacOS" "$STAGED_APP/Contents/Resources/web"

TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
[[ "$TARGET_DIR" = /* ]] || TARGET_DIR="$ROOT/$TARGET_DIR"
RELEASE_BIN="$TARGET_DIR/${CARGO_BUILD_TARGET:+$CARGO_BUILD_TARGET/}release/nocap"
cp "$RELEASE_BIN" "$STAGED_APP/Contents/Resources/nocap-server"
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
  -framework Speech \
  -framework AVFoundation \
  -framework Network \
  "$ROOT/macos/NocapApp.swift" \
  -o "$STAGED_APP/Contents/MacOS/nocap"

APP_VERSION="$(awk '
  /^\[/ { sec = $0; next }
  (sec == "" || sec == "[package]") && $0 ~ /^[[:space:]]*version[[:space:]]*=[[:space:]]*"/ {
    sub(/^[^"]*"/, ""); sub(/".*$/, ""); pkg = $0
  }
  sec == "[workspace.package]" && $0 ~ /^[[:space:]]*version[[:space:]]*=[[:space:]]*"/ {
    sub(/^[^"]*"/, ""); sub(/".*$/, ""); ws = $0
  }
  END { if (pkg != "") print pkg; else if (ws != "") print ws }
' "$ROOT/Cargo.toml")"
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
  <key>NSMicrophoneUsageDescription</key>
  <string>nocap uses the microphone when you dictate a message in Sessions.</string>
  <key>NSSpeechRecognitionUsageDescription</key>
  <string>nocap uses speech recognition to turn your spoken words into a message in Sessions.</string>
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
cat > "$STAGING/entitlements.plist" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>com.apple.security.device.audio-input</key>
  <true/>
</dict>
</plist>
EOF
codesign --force --sign "${SIGN_ID:--}" "$STAGED_APP/Contents/Resources/nocap-server"
codesign --force --entitlements "$STAGING/entitlements.plist" --sign "${SIGN_ID:--}" "$STAGED_APP"
codesign --verify --deep --strict "$STAGED_APP"

# macOS can atomically exchange two nonempty directories on the same volume.
# After the swap the EXIT trap removes the old bundle from the staging directory.
install_bundle() {
  swift - "$1" "$2" <<'SWIFT'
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
}

if [ "${NOCAP_SKIP_QUIT:-0}" != "1" ] && [ "${NOCAP_SKIP_APPLICATIONS_SYNC:-0}" != "1" ]; then
  # Never interrupt a live turn to install a build. Older servers lack this signal,
  # so leave them running as well and let the next launch pick up the new binary.
  if [[ "$(curl --noproxy '*' -fsS --max-time 2 http://127.0.0.1:4747/api/health 2>/dev/null \
      | plutil -extract active_work raw -o - - 2>/dev/null || true)" == "false" ]]; then
    osascript -e 'if application id "local.nocap.app" is running then tell application id "local.nocap.app" to quit' 2>/dev/null || true
  else
    echo "Keeping the current process running. The new binary will load on next launch."
  fi
fi
install_bundle "$STAGED_APP" "$APP"

echo "Done! Built: $APP"

# If an installed copy already exists in /Applications/nocap.app, keep it in sync automatically
if [ "${NOCAP_SKIP_APPLICATIONS_SYNC:-0}" != "1" ] && [ -d "/Applications/nocap.app" ] && [ -w "/Applications" ] && [ "$APP" != "/Applications/nocap.app" ]; then
  # Stage on the destination volume so the installed bundle stays complete during the copy.
  install_stage="$(mktemp -d "/Applications/.nocap.app.new.XXXXXXXX")"
  trap 'rm -rf "$STAGING" "$install_stage"' EXIT
  ditto "$APP" "$install_stage/nocap.app"
  codesign --verify --deep --strict "$install_stage/nocap.app"
  install_bundle "$install_stage/nocap.app" "/Applications/nocap.app"
  echo "Synced installed bundle: /Applications/nocap.app"
fi

#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP="$ROOT/nocap.app"
export PATH="/opt/homebrew/bin:$HOME/.cargo/bin:$HOME/.bun/bin:$PATH"

# Keep native build numbers above the old 1.9.34 even on a 0.x beta.
# Apple's numeric 4.2.2 fields hold (major + 1, minor), patch and beta
# sequence respectively. A final build sorts after every beta of its patch.
bundle_build_version() {
  local pattern='^(0|[1-9][0-9]?)\.(0|[1-9][0-9]?)\.(0|[1-9][0-9]?)(-beta\.(0|[1-9][0-9]?))?$'
  if [[ ! "$1" =~ $pattern ]]; then
    echo "Unsupported macOS version '$1'. Expected X.Y.Z or X.Y.Z-beta.N." >&2
    return 1
  fi
  local major="${BASH_REMATCH[1]}" minor="${BASH_REMATCH[2]}" patch="${BASH_REMATCH[3]}" sequence="${BASH_REMATCH[5]:-99}"
  if (( major > 98 )) || [[ "$1" == *-beta.99 ]]; then
    echo "Version '$1' exceeds the macOS build range. Increment the patch after beta.98." >&2
    return 1
  fi
  printf '%d.%d.%d\n' "$(( (major + 1) * 100 + minor ))" "$patch" "$sequence"
}

# Exercise packaging against a disposable project with synthetic build/signing tools.
if [[ "${1:-}" == --self-test ]]; then
  fixture="$(mktemp -d)"
  trap 'rm -rf "$fixture"' EXIT
  mkdir -p "$fixture"/{macos/koasr/native,docs/licenses,web/dist,target/release,nocap.app}
  cp "$ROOT/macos/build-app.sh" "$fixture/macos/"
  cp "$ROOT/macos/koasr/install-model.sh" "$fixture/macos/koasr/"
  cp "$ROOT/docs/licenses/KoASR-Model-Licenses.txt" "$fixture/docs/licenses/"
  touch "$fixture/target/release/nocap" "$fixture/nocap.app/original"
  touch "$fixture/macos/NocapApp.swift" "$fixture/macos/koasr/Decoder.swift" "$fixture/macos/koasr/native/KoASR.h"
  cat > "$fixture/macos/koasr/build-native.sh" <<'KOASR'
mkdir -p "$1"
touch "$1/libnocap_asr.a" "$1/KoASR-Engine-Licenses.txt"
KOASR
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
    if [[ "$(uname -m)" == arm64 ]]; then
      [[ " $* " == *" -D NOCAP_KOASR "* && " $* " == *"/libnocap_asr.a "* ]] || return 1
      [[ " $* " == *"/main.swift "* && " $* " == *"/koasr/Decoder.swift "* ]] || return 1
    fi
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
  if [[ "$(uname -m)" == arm64 ]]; then
    [[ -f "$fixture/nocap.app/Contents/Resources/KoASR-Engine-Licenses.txt" ]]
    cmp "$ROOT/docs/licenses/KoASR-Model-Licenses.txt" "$fixture/nocap.app/Contents/Resources/KoASR-Model-Licenses.txt"
    cmp "$ROOT/macos/koasr/install-model.sh" "$fixture/nocap.app/Contents/Resources/install-model.sh"
  fi
  plist="$fixture/nocap.app/Contents/Info.plist"
  [[ "$(plutil -extract CFBundleShortVersionString raw -o - "$plist")" == "2.4.6" ]]
  [[ "$(plutil -extract NocapVersion raw -o - "$plist")" == "2.4.6" ]]
  for major in 0 1; do
    echo "version = \"$major.9.35-beta.1\"" > "$fixture/Cargo.toml"
    bash "$fixture/macos/build-app.sh"
    prefix=$(( (major + 1) * 100 + 9 ))
    [[ "$(plutil -extract CFBundleShortVersionString raw -o - "$plist")" == "$major.9.35" ]]
    [[ "$(plutil -extract NocapVersion raw -o - "$plist")" == "$major.9.35-beta.1" ]]
    [[ "$(plutil -extract CFBundleVersion raw -o - "$plist")" == "$prefix.35.1" ]]
    [[ "$(bundle_build_version "$major.9.35-beta.10")" == "$prefix.35.10" ]]
    [[ "$(bundle_build_version "$major.9.35")" == "$prefix.35.99" ]]
    [[ "$(bundle_build_version "$major.9.36-beta.1")" == "$prefix.36.1" ]]
  done
  if bundle_build_version 0.9.35-beta.99 2>/dev/null; then exit 1; fi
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

swift_inputs=("$ROOT/macos/NocapApp.swift")
if [[ "$(uname -m)" == arm64 ]]; then
  voice="$ROOT/macos/koasr"
  bash "$voice/build-native.sh" "$TARGET_DIR/koasr"
  cp "$TARGET_DIR/koasr/KoASR-Engine-Licenses.txt" "$ROOT/docs/licenses/KoASR-Model-Licenses.txt" "$STAGED_APP/Contents/Resources/"
  install -m 0644 "$voice/install-model.sh" "$STAGED_APP/Contents/Resources/"
  # Multi-file Swift executables require top-level statements in main.swift.
  cp "$ROOT/macos/NocapApp.swift" "$STAGING/main.swift"
  swift_inputs=(
    -D NOCAP_KOASR -import-objc-header "$voice/native/KoASR.h"
    "$STAGING/main.swift" "$voice"/*.swift "$TARGET_DIR/koasr/libnocap_asr.a"
    -lc++ -framework Accelerate -framework Foundation -framework Metal -framework MetalKit
  )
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
  "${swift_inputs[@]}" \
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
BUILD_VERSION="$(bundle_build_version "$APP_VERSION")"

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
  <string>${BUILD_VERSION}</string>
  <key>CFBundleShortVersionString</key>
  <string>${APP_VERSION%%-*}</string>
  <key>NocapVersion</key>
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

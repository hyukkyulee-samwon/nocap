#!/usr/bin/env bash
# Offline by default. An optional model + WAVs also exercise the native decoder.
set -euo pipefail
cd "$(dirname "$0")/../.."
out="$(mktemp -d)"
trap 'rm -r "$out"' EXIT
target="$(uname -m)-apple-macos13.0"
voice=macos/koasr
swiftc -swift-version 6 -target "$target" -parse-as-library \
    "$voice"/{KoASRStream,KoASRRecording,tests/StreamTests}.swift -o "$out/stream-tests"
"$out/stream-tests"
swiftc -swift-version 6 -target "$target" -parse-as-library \
    "$voice"/{KoASRStream,KoASRDecoder,tests/WarmthTests}.swift -o "$out/warmth-tests"
"$out/warmth-tests"
swiftc -O -swift-version 6 -target "$target" \
    "$voice"/{KoASRModel,tests/ModelTests}.swift -o "$out/model-tests"
"$out/model-tests" "$@"

if [[ "$(uname -m)" == arm64 ]]; then
    cp macos/NocapApp.swift "$out/main.swift"
    args=(-target "$target" -D NOCAP_KOASR -import-objc-header "$voice/native/KoASR.h")
    swiftc -typecheck "${args[@]}" "$out/main.swift" "$voice"/*.swift
    if [[ $# -ge 2 ]]; then
        "$voice/build-native.sh"
        swiftc -O -swift-version 6 -parse-as-library "${args[@]}" "$voice"/*.swift \
            "$voice/tests/Replay.swift" target/koasr/libnocap_asr.a -lc++ \
            -framework Accelerate -framework Metal -framework MetalKit -o "$out/replay"
        "$out/replay" "$@"
    fi
fi

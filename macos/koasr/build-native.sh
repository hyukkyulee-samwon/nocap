#!/bin/bash
# Build the arm64 dictation engine, independently of the optional model.
# No third-party checkout, build tools or model weights go in the app.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
cache="${1:-$root/target/koasr}"
mkdir -p "$cache"
cache="$(cd "$cache" && pwd)"
revision=2e8daf3f1fc36976ee8349edc49b975a469b8e99
sha256=6c9535a18d8a7f5b587a6de30b2abebb692ffe7fec94349bf90906cfcdbbf926
src="$cache/transcribe.cpp-$revision"
build="$cache/build-$revision"

if [[ ! -d "$src" ]]; then
    temp="$(mktemp -d "$cache/source.XXXXXXXX")"
    trap 'rm -rf "$temp"' EXIT
    /usr/bin/curl -q --fail --silent --show-error --location --retry 2 \
        --proto '=https' --proto-redir '=https' --connect-timeout 20 --max-time 600 \
        --output "$temp/archive.tar.gz" \
        "https://codeload.github.com/minpeter/transcribe.cpp/tar.gz/$revision"
    if [[ "$(/usr/bin/shasum -a 256 < "$temp/archive.tar.gz")" != "$sha256  -" ]]; then
        echo 'transcribe.cpp source SHA-256 did not match.' >&2
        exit 1
    fi
    tar -xzf "$temp/archive.tar.gz" -C "$temp"
    mv "$temp/transcribe.cpp-$revision" "$src"
fi

# Use CMake from PATH, or provision it locally without changing the system.
if command -v cmake >/dev/null; then
    cmake=cmake
elif command -v uv >/dev/null; then
    cmake="$cache/cmake-env/bin/cmake"
    if [[ ! -x "$cmake" ]]; then
        uv venv "$cache/cmake-env"
        uv pip install --python "$cache/cmake-env/bin/python" cmake==3.31.6
    fi
else
    echo 'Building KoASR on Apple Silicon requires CMake or uv.' >&2
    exit 1
fi

# Embed Metal kernels. Map absolute paths out of ggml diagnostics for distribution.
flags="-ffile-prefix-map=\"$src=transcribe.cpp\""
# CMake can shorten /private/tmp to /tmp on macOS. Map both spellings
# so ggml assertion messages do not disclose the build directory.
case "$src" in
    /private/tmp/*|/private/var/*) flags+=" -ffile-prefix-map=\"${src#/private}=transcribe.cpp\"" ;;
esac
"$cmake" -S "$src" -B "$build" -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_OSX_ARCHITECTURES=arm64 -DCMAKE_OSX_DEPLOYMENT_TARGET=13.0 \
    -DCMAKE_C_FLAGS:STRING="$flags" -DCMAKE_CXX_FLAGS:STRING="$flags" \
    -DTRANSCRIBE_BUILD_TESTS=OFF -DTRANSCRIBE_BUILD_EXAMPLES=OFF \
    -DTRANSCRIBE_METAL=ON -DGGML_METAL_EMBED_LIBRARY=ON \
    -DGGML_NATIVE=OFF -DGGML_CCACHE=OFF -DGGML_OPENMP=OFF
"$cmake" --build "$build" --parallel 6 --target transcribe
xcrun clang++ -std=c++17 -Os -arch arm64 -mmacosx-version-min=13.0 \
    -ffile-prefix-map="$root=nocap" -DTRANSCRIBE_STATIC -I"$src/include" -c "$here/native/KoASR.cpp" -o "$build/KoASR.o"
ggml="$build/ggml/src"
xcrun libtool -static -no_warning_for_no_symbols -o "$build/libnocap_asr.a" \
    "$build/KoASR.o" "$build/src/libtranscribe.a" "$ggml/libggml.a" \
    "$ggml/libggml-base.a" "$ggml/libggml-cpu.a" "$ggml/ggml-metal/libggml-metal.a"
mv "$build/libnocap_asr.a" "$cache/libnocap_asr.a"
cat "$src/LICENSE" "$src/THIRD-PARTY-LICENSES.md" > "$cache/KoASR-Engine-Licenses.txt"

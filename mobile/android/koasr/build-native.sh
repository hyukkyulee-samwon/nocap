#!/usr/bin/env bash
# Cross-build only the engine. The verified, optional weights are installed separately.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../../.." && pwd)"
ndk="${1:?Pass the Android NDK directory}"
sdk="${2:?Pass the Android SDK directory}"
dest="${3:?Pass the generated libraries directory}"
licenses="${4:?Pass the generated assets directory}"
cache="$root/target/koasr"
revision=2e8daf3f1fc36976ee8349edc49b975a469b8e99
sha256=6c9535a18d8a7f5b587a6de30b2abebb692ffe7fec94349bf90906cfcdbbf926
src="$cache/transcribe.cpp-$revision"
build="$cache/android-arm64-$revision"
mkdir -p "$build" "$dest" "$licenses"

if [[ ! -d "$src" ]]; then
    tmp="$(mktemp -d "$cache/android.XXXXXXXX")"
    trap 'rm -rf "$tmp"' EXIT
    curl -q --fail --silent --show-error --location --retry 2 --proto '=https' --proto-redir '=https' \
        --connect-timeout 20 --max-time 600 --output "$tmp/archive.tar.gz" \
        "https://codeload.github.com/minpeter/transcribe.cpp/tar.gz/$revision"
    if command -v sha256sum >/dev/null; then
        actual="$(sha256sum < "$tmp/archive.tar.gz")"
    else
        actual="$(shasum -a 256 < "$tmp/archive.tar.gz")"
    fi
    [[ "${actual%% *}" = "$sha256" ]] || { echo "transcribe.cpp checksum mismatch" >&2; exit 1; }
    tar -xzf "$tmp/archive.tar.gz" -C "$tmp"
    mv "$tmp/transcribe.cpp-$revision" "$src"
fi

tools="$sdk/cmake/3.22.1/bin"
if [[ -x "$tools/cmake" ]]; then
    export PATH="$tools:$PATH"
fi
command -v cmake >/dev/null && command -v ninja >/dev/null || {
    echo "Install CMake 3.22.1 from Android SDK Tools or provide cmake and ninja on PATH." >&2; exit 1
}
flags="-ffile-prefix-map=\"$src=transcribe.cpp\""
# CMake can shorten /private/tmp to /tmp on macOS. Map both spellings
# so ggml assertion messages do not disclose the build directory.
case "$src" in
    /private/tmp/*|/private/var/*) flags+=" -ffile-prefix-map=\"${src#/private}=transcribe.cpp\"" ;;
esac
cmake -S "$src" -B "$build" -G Ninja -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_TOOLCHAIN_FILE="$ndk/build/cmake/android.toolchain.cmake" \
    -DANDROID_ABI=arm64-v8a -DANDROID_PLATFORM=android-26 -DANDROID_STL=c++_static \
    -DANDROID_SUPPORT_FLEXIBLE_PAGE_SIZES=ON -DCMAKE_POSITION_INDEPENDENT_CODE=ON \
    -DCMAKE_C_FLAGS:STRING="$flags" -DCMAKE_CXX_FLAGS:STRING="$flags" \
    -DTRANSCRIBE_BUILD_SHARED=OFF -DTRANSCRIBE_BUILD_TESTS=OFF -DTRANSCRIBE_BUILD_EXAMPLES=OFF \
    -DTRANSCRIBE_METAL=OFF -DGGML_NATIVE=OFF -DGGML_CCACHE=OFF -DGGML_OPENMP=OFF \
    -DGGML_CPU_ARM_ARCH=armv8.2-a+dotprod+fp16
cmake --build "$build" --target transcribe --parallel 5

# Reuse the Mac decoder's language, transcript style and error handling.
shared="$root/macos/koasr/native"
case "$(uname -s)" in
    Darwin) platform=darwin-x86_64 ;;
    Linux)  platform=linux-x86_64 ;;
    *) echo "The Android engine builds on macOS and Linux." >&2; exit 1 ;;
esac
tools="$ndk/toolchains/llvm/prebuilt/$platform/bin"
ggml="$build/ggml/src"
lib=libnocap_koasr.so
"$tools/aarch64-linux-android26-clang++" -std=c++17 -O2 -fPIC -fvisibility=hidden \
    -ffile-prefix-map="$root=nocap" -DTRANSCRIBE_STATIC -I"$src/include" -I"$shared" \
    "$here/KoAsrJni.cpp" "$shared/KoASR.cpp" -shared -static-libstdc++ \
    -Wl,--start-group "$build/src/libtranscribe.a" "$ggml/libggml.a" "$ggml/libggml-base.a" \
    "$ggml/libggml-cpu.a" -Wl,--end-group -llog -landroid -latomic -ldl -lm \
    -Wl,-soname,"$lib",--gc-sections,--exclude-libs,ALL,--no-undefined,-z,max-page-size=16384,-z,common-page-size=16384 \
    -o "$build/$lib"
"$tools/llvm-strip" --strip-unneeded "$build/$lib" -o "$dest/$lib"
cat "$src/LICENSE" "$src/THIRD-PARTY-LICENSES.md" > "$licenses/KoASR-Engine-Licenses.txt"
cp "$root/docs/licenses/KoASR-Model-Licenses.txt" "$licenses/"

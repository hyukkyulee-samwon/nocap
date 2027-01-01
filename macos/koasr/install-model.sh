#!/bin/bash
# Install the optional on-device Mac dictation model. The weights stay outside
# the signed application. Original model and license (Apache 2.0):
# https://huggingface.co/minpeter/koasr-nano-450m-gguf
# Pass '' as the first argument to install a local copy at the default path.
set -euo pipefail
umask 077

name=koasr-nano-450m-v5.1.3-Q8_0.gguf
revision=f052263e538c844f503483e1acc9aaec262c75d9
sha256=6d622caeccf1562ae0ba5a58f62c0210abed43f0be16b093015fbf25ab18c93d
bytes=527797280
destination="${1:-$HOME/Library/Application Support/nocap/Models/$name}"
source_file="${2:-}"

if [[ $# -gt 2 || "$destination" != *.gguf || "$destination" == -* || -L "$destination" ||
      ( -e "$destination" && ! -f "$destination" ) || ( -n "$source_file" && ! -f "$source_file" ) ]]; then
    echo "Usage: $0 [destination.gguf [local-source.gguf]]" >&2
    exit 2
fi

echo "KoASR Nano 450M by minpeter, based on Cohere Transcribe 2.0 Nano (Apache 2.0)."
echo "License and attribution in KoASR-Model-Licenses.txt in app resources or docs/licenses."

valid_model() {
    [[ -f "$1" && ! -L "$1" && "$(/usr/bin/stat -f %z "$1")" == "$bytes" ]] &&
        [[ "$(/usr/bin/shasum -a 256 < "$1")" == "$sha256  -" ]]
}

if valid_model "$destination"; then
    echo "KoASR Nano is already installed and verified."
    exit 0
fi

directory="$(dirname "$destination")"
mkdir -p "$directory"
temporary="$(mktemp "$directory/.koasr-download.XXXXXXXX")"
trap 'if [[ -f "$temporary" ]]; then unlink "$temporary"; fi' EXIT

if [[ -n "$source_file" ]]; then
    cat < "$source_file" > "$temporary"
else
    echo "Downloading KoASR Nano (503 MiB, Apache 2.0) from Hugging Face."
    /usr/bin/curl -q --fail --location --show-error --progress-bar \
        --proto '=https' --proto-redir '=https' --connect-timeout 20 --max-time 1800 \
        --retry 2 --max-filesize "$bytes" --output "$temporary" \
        "https://huggingface.co/minpeter/koasr-nano-450m-gguf/resolve/$revision/$name"
fi

if ! valid_model "$temporary"; then
    echo "KoASR model size or SHA-256 did not match. Installation cancelled." >&2
    exit 1
fi
mv "$temporary" "$destination"
echo "KoASR Nano installed and verified."

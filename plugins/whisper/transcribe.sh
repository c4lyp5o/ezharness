#!/bin/sh
set -eu

if [ -x /voice/recognizer ]; then
    recognizer=/voice/recognizer
else
    recognizer=whisper-cli
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
# Decode only the bytes piped in by the gateway. Reject audio over two minutes
# even if the sender's metadata omits or understates the duration.
ffmpeg -nostdin -hide_banner -loglevel error -protocol_whitelist pipe -i pipe:0 \
    -map 0:a:0 -ac 1 -ar 16000 -c:a pcm_s16le -t 121 "$work/voice.wav"
[ "$(wc -c < "$work/voice.wav")" -le 3840100 ] || exit 1
"$recognizer" -m /voice/model -f "$work/voice.wav" \
    -l "${EZHARNESS_PLUGIN_WHISPER__LANGUAGE:-auto}" -nt -np -ng -t 4 \
    -otxt -of "$work/voice" >/dev/null
cat "$work/voice.txt"

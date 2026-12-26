#!/voice/recognizer/bin/python -I
"""Print what is said in each recording sent to it, with the model kept loaded.

The gateway sends a line {"bytes": N} and N bytes of audio for each voice note.
The answer is a line {"bytes": N} and N bytes of text, or a line {"error": "..."}.
"""
import json
import os
import subprocess
import sys

import numpy
from faster_whisper import WhisperModel

# Decode only the bytes piped in by the gateway. Reject audio over two minutes
# even if the sender's metadata omits or understates the duration.
DECODE = "ffmpeg -nostdin -hide_banner -loglevel error -protocol_whitelist pipe -i pipe:0 -map 0:a:0 -ac 1 -ar 16000 -f s16le -t 121 pipe:1"
MOST = 8 << 20

language = os.environ.get("EZHARNESS_PLUGIN_FASTER_WHISPER__LANGUAGE", "auto")
model = WhisperModel("/voice/model", device="cpu", compute_type="int8", cpu_threads=4)
source, out = sys.stdin.buffer, sys.stdout.buffer


def answer(header):
    out.write(json.dumps(header).encode() + b"\n")


def transcribe(audio):
    pcm = subprocess.run(DECODE.split(), input=audio, stdout=subprocess.PIPE, check=True).stdout
    if len(pcm) > 2 * 60 * 16000 * 2:
        raise ValueError("it is over two minutes")
    # Without the voice filter, Whisper makes up words for silence.
    segments, _ = model.transcribe(
        numpy.frombuffer(pcm, numpy.int16).astype(numpy.float32) / 32768,
        language=None if language == "auto" else language,
        vad_filter=True,
    )
    return "".join(s.text for s in segments).strip()


for line in source:
    size = json.loads(line)["bytes"]
    if not 0 < size <= MOST:
        sys.exit(f"a recording of {size} bytes")
    audio = source.read(size)
    try:
        text = transcribe(audio).encode()
    except (subprocess.CalledProcessError, ValueError) as e:
        answer({"error": str(e)})
    else:
        answer({"bytes": len(text)})
        out.write(text)
    out.flush()

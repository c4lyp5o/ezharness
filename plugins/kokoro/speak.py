#!/voice/program/bin/python -I
"""Kokoro, loaded once. For each JSON line {"text": ...} on stdin, a line
{"bytes": N} and N bytes of WAV on stdout, or a line {"error": ...}."""
import os
import sys

# Only the sound goes to stdout: whatever else prints goes to stderr.
out = os.fdopen(os.dup(1), "wb")
os.dup2(2, 1)

import glob  # noqa: E402
import io  # noqa: E402
import json  # noqa: E402
import wave  # noqa: E402

import numpy as np  # noqa: E402
import onnxruntime as ort  # noqa: E402
from kokoro_onnx import Kokoro  # noqa: E402


def setting(name, default):
    return os.environ.get(f"EZHARNESS_PLUGIN_KOKORO__{name}", "").strip() or default


models = sorted(glob.glob("/voice/model/*.onnx"))
voices = sorted(glob.glob("/voice/model/voices*.bin"))
if not models or not voices:
    sys.exit("the voice folder needs a Kokoro model (.onnx) and its voices (voices-….bin)")
voice, lang = setting("VOICE", "af_heart"), setting("LANG", "en-us")
try:
    speed = float(setting("SPEED", "1"))
    assert 0.5 <= speed <= 2
except (ValueError, AssertionError):
    sys.exit("EZHARNESS_PLUGIN_KOKORO__SPEED must be a number from 0.5 to 2")

options = ort.SessionOptions()
# Its memory pool makes it about a third faster, and holds about 450 MB more.
options.enable_cpu_mem_arena = setting("SMALL_MEMORY", "0").lower() not in ("1", "yes", "true")
kokoro = Kokoro.from_session(ort.InferenceSession(models[0], options, providers=["CPUExecutionProvider"]), voices[0])
if voice not in kokoro.get_voices():
    sys.exit(f"Kokoro has no voice {voice}. Some it has: {', '.join(sorted(kokoro.get_voices())[:12])}")
# Its first run is slower: not for an answer.
kokoro.create("Ready.", voice=voice, speed=speed, lang=lang)
print(f"kokoro: ready, voice {voice}, speed {speed}", file=sys.stderr, flush=True)

for line in sys.stdin.buffer:
    try:
        samples, rate = kokoro.create(json.loads(line)["text"], voice=voice, speed=speed, lang=lang)
        sound = io.BytesIO()
        with wave.open(sound, "wb") as w:
            w.setnchannels(1)
            w.setsampwidth(2)
            w.setframerate(rate)
            w.writeframes((np.clip(samples, -1, 1) * 32767).astype("<i2").tobytes())
        data = sound.getvalue()
        out.write(json.dumps({"bytes": len(data)}).encode() + b"\n" + data)
    except Exception as e:  # it keeps running for the next answer
        out.write(json.dumps({"error": f"{type(e).__name__}: {e}"}).encode() + b"\n")
    out.flush()

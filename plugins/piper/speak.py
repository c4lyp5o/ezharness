#!/voice/program/bin/python -I
"""Say the text on stdin: sound goes to stdout."""
import glob
import io
import sys
import wave

try:
    from piper_tts import PiperVoice
except ImportError:  # what it was called before
    from piper import PiperVoice

voices = sorted(glob.glob("/voice/model/*.onnx"))
if not voices:
    sys.exit("the voice folder has no .onnx file in it")
sound = io.BytesIO()
with wave.open(sound, "wb") as out:
    PiperVoice.load(voices[0]).synthesize_wav(sys.stdin.buffer.read().decode(), out)
sys.stdout.buffer.write(sound.getvalue())

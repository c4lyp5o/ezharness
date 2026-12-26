#!/voice/recognizer/bin/python -I
"""Print what is said in the recording on stdin."""
import json
import subprocess
import sys

from vosk import KaldiRecognizer, Model, SetLogLevel

# Decode only the bytes piped in by the gateway. Reject audio over two minutes
# even if the sender's metadata omits or understates the duration.
DECODE = "ffmpeg -nostdin -hide_banner -loglevel error -protocol_whitelist pipe -i pipe:0 -map 0:a:0 -ac 1 -ar 16000 -f s16le -t 121 pipe:1"
pcm = subprocess.run(DECODE.split(), stdout=subprocess.PIPE, check=True).stdout
if len(pcm) > 2 * 60 * 16000 * 2:
    sys.exit("it is over two minutes")

SetLogLevel(-1)
recognizer = KaldiRecognizer(Model("/voice/model"), 16000)
said = []
for at in range(0, len(pcm), 8000):
    if recognizer.AcceptWaveform(pcm[at:at + 8000]):
        said.append(json.loads(recognizer.Result())["text"])
said.append(json.loads(recognizer.FinalResult())["text"])
print(" ".join(filter(None, said)))

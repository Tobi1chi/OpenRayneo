"""Persistent local ASR. stdin: uint32le byte length + mono s16le PCM."""
import sys, os, struct, json
import numpy as np
from faster_whisper import WhisperModel

def emit(**kwargs):
    print(json.dumps(kwargs,ensure_ascii=True),flush=True)

model = WhisperModel(os.getenv("WHISPER_MODEL","small"),device="cpu",compute_type="int8")
emit(ready=True)
while True:
    header=sys.stdin.buffer.read(4)
    if not header:
        break
    size,=struct.unpack('<I',header)
    if size<6400 or size>480000 or size%2:
        break
    buf=sys.stdin.buffer.read(size)
    if len(buf)!=size:
        break
    try:
        audio=np.frombuffer(buf,dtype='<i2').astype(np.float32)/32768
        segments,_=model.transcribe(audio,language=os.getenv("WHISPER_LANG","zh") or None,
            beam_size=3,condition_on_previous_text=False,temperature=0)
        emit(text=''.join(s.text for s in segments if s.no_speech_prob<.72).strip())
    except Exception:
        emit(error=True)

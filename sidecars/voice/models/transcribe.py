import io
import json
import os
import wave
from http.client import HTTPConnection
from urllib.parse import urlsplit


url = urlsplit(os.environ["VOICE_TRANSCRIBE_URL"])
if url.scheme != "http" or url.hostname != "127.0.0.1" or not url.port or url.username or url.query:
    raise ValueError("local transcription endpoint required")


def transcribe(pcm, submitted=None):
    data = io.BytesIO()
    with wave.open(data, "wb") as wav:
        wav.setparams((1, 2, 16000, 0, "NONE", ""))
        wav.writeframes(pcm)
    conn = HTTPConnection("127.0.0.1", url.port, timeout=15)
    try:
        conn.request("POST", url.path, data.getvalue(), {"Content-Type": "audio/wav"})
        if submitted:
            submitted.set()
        response = conn.getresponse()
        if response.status != 200:
            raise ValueError("transcription unavailable")
        result = json.load(response)
    finally:
        conn.close()
    confidence = result.get("confidence")
    if confidence is not None and (type(confidence) not in (float, int) or not 0 <= confidence <= 1):
        raise ValueError("invalid transcription confidence")
    return {"text": result["text"].strip(), "confidence": confidence}

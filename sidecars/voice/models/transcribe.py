import http.client
import io
import json
import math
import wave
from urllib.parse import urlsplit


def wav_bytes(pcm):
    if not pcm or len(pcm) % 2 or len(pcm) > 960000:
        raise ValueError("invalid PCM")
    out = io.BytesIO()
    with wave.open(out, "wb") as wav:
        wav.setparams((1, 2, 16000, 0, "NONE", "not compressed")); wav.writeframes(pcm)
    return out.getvalue()


def local_transcriber(url):
    endpoint = urlsplit(url)
    if (endpoint.scheme != "http" or endpoint.hostname != "127.0.0.1"
            or not endpoint.port or endpoint.username or endpoint.password
            or endpoint.query or endpoint.fragment or not endpoint.path):
        raise ValueError("explicit loopback STT adapter required")

    def transcribe(pcm):
        connection = http.client.HTTPConnection("127.0.0.1", endpoint.port, timeout=20)
        try:
            connection.request("POST", endpoint.path, wav_bytes(pcm), {"Content-Type": "audio/wav"})
            response = connection.getresponse()
            if response.status != 200:
                raise ValueError("STT unavailable")
            result = json.loads(response.read(65536))
            text, confidence = result["text"], result.get("confidence")
            if not isinstance(text, str):
                raise ValueError("invalid STT response")
            if type(confidence) not in (float, int) or not math.isfinite(confidence) or not 0 <= confidence <= 1:
                confidence = None
            return {"text": text, "confidence": confidence}
        finally:
            connection.close()

    return transcribe

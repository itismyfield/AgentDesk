import base64
import io
import json
import subprocess
import sys
import threading
import unittest
import wave
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path


class VoiceTranscription(unittest.TestCase):
    def test_voice_local_transcription_contract(self):
        pcm = b"\x03\x01" * 320

        responses = iter([(503, {}), (200, {"text": "요청 42"}), (200, {"text": "요청", "confidence": 2})])

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                data = self.rfile.read(int(self.headers["Content-Length"]))
                with wave.open(io.BytesIO(data)) as wav:
                    valid = (self.path == "/transcribe" and self.headers["Content-Type"] == "audio/wav"
                             and wav.getparams()[:3] == (1, 2, 16000) and wav.readframes(320) == pcm)
                status, body = next(responses)
                self.send_response(status if valid else 400)
                self.end_headers()
                self.wfile.write(json.dumps(body).encode())

        with HTTPServer(("127.0.0.1", 0), Handler) as server:
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                def run(url):
                    return subprocess.run(
                        [sys.executable, "-m", "models.worker", "transcribe"],
                        cwd=Path(__file__).resolve().parents[1], env={"VOICE_TRANSCRIBE_URL": url},
                        input=(base64.b64encode(pcm) + b"\n") * 3, capture_output=True, timeout=5,
                    )

                result = run(f"http://127.0.0.1:{server.server_port}/transcribe")
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(list(map(json.loads, result.stdout.splitlines())),
                                 [None, {"text": "요청 42", "confidence": None}, None])
                self.assertNotEqual(run("https://example.invalid/transcribe").returncode, 0)
            finally:
                server.shutdown()
                thread.join()

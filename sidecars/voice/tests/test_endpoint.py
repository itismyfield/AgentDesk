import io
import json
import runpy
from pathlib import Path
import sys
import tempfile
from threading import Thread
import unittest
import wave
from http.server import BaseHTTPRequestHandler, HTTPServer

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "models"))
from endpoint import load_endpoint
from transcribe import local_transcriber
from worker import serve


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        with wave.open(io.BytesIO(self.rfile.read(int(self.headers["Content-Length"])))) as wav:
            if (wav.getnchannels(), wav.getsampwidth(), wav.getframerate()) != (1, 2, 16000):
                self.send_error(400)
                return
        if self.path == "/redirect":
            self.send_response(302)
            self.send_header("Location", "http://192.0.2.1/")
            self.end_headers()
        else:
            self.send_response(200)
            self.end_headers()
            self.wfile.write(json.dumps({"text": "상태 확인", "confidence": 0.91}).encode())


class ListenEndpointTests(unittest.TestCase):
    def test_bench_normalization_and_edit_distance(self):
        bench = runpy.run_path(str(Path(__file__).resolve().parents[1] / "bench" / "listen.py"))
        self.assertEqual(bench["normalized"]("상태, 확인 １２３!"), "상태확인123")
        self.assertEqual(bench["distance"]("상태확인", "상태확정"), 1)
        self.assertEqual(bench["distance"]("상태확인", ""), 4)

    def test_model_readiness_rejects_missing_wrong_file(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "smart-turn-v3.2-cpu.onnx"
            with self.assertRaises(ValueError):
                load_endpoint(path)
            path.write_bytes(b"not a model")
            with self.assertRaises(ValueError):
                load_endpoint(path)

    def test_local_adapter_blocks_other_hosts_and_redirects(self):
        for address in ("http://192.0.2.1/stt", "https://127.0.0.1:9/stt", "http://127.0.0.1:9/stt?token=fixture"):
            with self.assertRaises(ValueError):
                local_transcriber(address)
        with HTTPServer(("127.0.0.1", 0), Handler) as server:
            thread = Thread(target=server.serve_forever)
            thread.start()
            try:
                base = f"http://127.0.0.1:{server.server_port}"
                self.assertEqual(local_transcriber(base + "/stt")(bytes(320)),
                                 {"text": "상태 확인", "confidence": 0.91})
                with self.assertRaises(ValueError):
                    local_transcriber(base + "/redirect")(bytes(320))
            finally:
                server.shutdown()
                thread.join()

    def test_worker_warm_and_result_only(self):
        requests = '\n'.join(json.dumps(request) for request in [
            {"id": 1, "op": "warm"},
            {"id": 2, "op": "turn", "pcm": "AAA="},
            {"id": 3, "op": "transcribe", "pcm": "AAA="},
            {"id": 4, "op": "transcribe", "pcm": "not valid base64"},
        ])
        output = io.StringIO()
        serve(lambda pcm: 0.8, lambda pcm: {"text": "합성", "confidence": 1}, io.StringIO(requests), output)
        results = {item["id"]: item for item in map(json.loads, output.getvalue().splitlines())}
        self.assertEqual(results[1], {"id": 1, "ok": True, "result": True})
        self.assertEqual(results[2], {"id": 2, "ok": True, "result": True})
        self.assertEqual(results[3]["result"]["text"], "합성")
        self.assertEqual(results[4], {"id": 4, "ok": False})


if __name__ == "__main__":
    unittest.main()

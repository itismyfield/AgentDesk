import base64
from concurrent.futures import ThreadPoolExecutor
import json
import sys
from threading import Lock
from endpoint import load_endpoint
from transcribe import local_transcriber


def serve(probability, transcribe, source=sys.stdin, output=sys.stdout):
    lock = Lock()
    def warm(pcm):
        probability(pcm); transcribe(pcm)
        return True
    operations = {"warm": warm, "turn": lambda pcm: probability(pcm) > 0.5, "transcribe": transcribe}
    def run(request):
        reply = {"id": request["id"], "ok": False}
        try:
            op = request["op"]
            pcm = bytes(32000) if op == "warm" else base64.b64decode(request["pcm"], validate=True)
            if not 0 < len(pcm) <= 960000 or len(pcm) % 2:
                raise ValueError("invalid PCM")
            reply.update(ok=True, result=operations[op](pcm))
        except Exception:
            pass
        with lock:
            print(json.dumps(reply), file=output, flush=True)

    with ThreadPoolExecutor(max_workers=1) as turn, ThreadPoolExecutor(max_workers=1) as stt:
        for line in source:
            request = json.loads(line)
            (stt if request["op"] == "transcribe" else turn).submit(run, request)


if __name__ == "__main__":
    serve(load_endpoint(sys.argv[1]), local_transcriber(sys.argv[2]))

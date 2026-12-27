import base64
import json
import sys

if sys.argv[1] == "end":
    from .endpoint import load_endpoint
    process = load_endpoint()
else:
    from .transcribe import transcribe as process

for line in sys.stdin.buffer:
    try:
        reply = json.dumps(process(base64.b64decode(line)), allow_nan=False)
    except Exception:
        reply = "null"
    print(reply, flush=True)

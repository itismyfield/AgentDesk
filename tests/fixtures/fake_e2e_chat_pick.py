#!/usr/bin/python3 -I
import json
import pathlib
import sys

selection = ["codex", "gpt-5.1-codex", "high"]
request = json.load(sys.stdin)
if (
    sys.argv[1:] != ["chat", "중"]
    or set(request) != {"task", "candidates"}
    or request["task"] not in (None, "Compare the synthetic sample.")
    or selection not in request["candidates"]
):
    sys.exit(1)
with (pathlib.Path(__file__).resolve().parent.parent / "chat-picks.jsonl").open("a") as log:
    log.write(json.dumps(selection) + "\n")
print(json.dumps(selection))

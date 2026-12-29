#!/usr/bin/env python3
import json
import sys


def reply(run):
    if sys.argv[1] == "draft":
        count = 1 if run["item"]["id"] == "first" else 2
        return {"status": "ok", "outputs": {"pages": list(range(count))}}
    pages = run["inputs"]["make"]["pages"]["value"]
    return {"status": "ok", "measures": {"pages": len(pages)}}


if __name__ == "__main__":
    runs = json.load(sys.stdin)["runs"]
    json.dump({"results": {r["run_id"]: reply(r) for r in runs}}, sys.stdout)

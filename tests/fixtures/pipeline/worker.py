#!/usr/bin/env python3
from __future__ import annotations

import json
import os
import pathlib
import signal
import sys
import time

HERE = pathlib.Path(__file__).resolve().parent


def answer(job: dict, run: dict) -> dict | None:
    if job.get("mode") == "cancel":
        return {"status": "failed", "reason": "중단"}
    try:
        given = HERE / f"{job['tool']}-{run['item']['id']}.answer"
        return json.loads(given.read_text(encoding="utf-8"))
    except FileNotFoundError:
        pass
    if job["tool"] == "skip":
        return {"status": "ok", "measures": {"skip": run["item"]["id"] == job["with"]["item"]}}
    inputs = run["inputs"]
    made = inputs.get("land", {}).get("main") or inputs.get("make", {}).get("doc", {})
    made = made.get("value")
    if job["tool"] in ("land", "ship"):
        return {"status": "ok", "outputs": {"main": made}}
    word = job["with"].get("word", run["item"]["title"])
    if "criteria" in run.get("submit", {}):
        marks = [
            {"id": by["id"], "pass": word in made["text"], "reason": f"{word}이 빠졌습니다"}
            for by in run["criteria"]
        ]
        return {"status": "ok", "criteria": marks}
    if job["tool"] == "lane":
        reasons = [reason for failure in run["feedback"] for reason in failure["reasons"]]
        outputs = {"doc": {"text": " ".join(["초안", *reasons])}}
        return {"status": "ok", "outputs": outputs, "handle": {"session": run["item"]["id"]}}
    if word in made["text"]:
        return {"status": "ok", "measures": {"score": 1}}
    failure = {"class": "default", "reasons": [f"{word}이 빠졌습니다"]}
    return {"status": "ok", "measures": {"score": 0}, "failures": [failure]}


def main() -> None:
    job = json.load(sys.stdin)
    results = {}
    for run in job["runs"]:
        name = f"{job['tool']}-{run['item']['id']}"
        call = {
            **job, "runs": [run], "together": len(job["runs"]),
            "env": sorted(os.environ), "argv": sys.argv[1:],
        }
        with (HERE / f"{name}.calls").open("a", encoding="utf-8") as calls:
            calls.write(json.dumps(call) + "\n")
        while (HERE / f"{name}.hold").exists():
            time.sleep(0.01)
        if (HERE / f"{name}.terminated").exists():
            os.kill(os.getpid(), signal.SIGTERM)
        broken = HERE / f"{name}.broken"
        if broken.exists():
            sys.exit(broken.read_text(encoding="utf-8"))
        result = answer(job, run)
        if result is not None:
            results[run["run_id"]] = result
    json.dump({"results": results}, sys.stdout)


main()

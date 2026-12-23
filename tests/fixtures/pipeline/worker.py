#!/usr/bin/env python3
import json
import pathlib
import sys
import time

HERE = pathlib.Path(__file__).resolve().parent


def answer(job: dict, run: dict) -> dict:
    if job.get("mode") == "cancel":
        return {"status": "failed", "reason": "중단"}
    if (HERE / f"{job['tool']}-{run['item']['id']}.pending").exists():
        handle = {"session": run["item"]["id"]}
        return {"status": "pending", "check_after_s": 1, "handle": handle}
    made = run["inputs"].get("make", {}).get("doc", {}).get("value")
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
        return {"status": "ok", "outputs": {"doc": {"text": " ".join(["초안", *reasons])}}}
    if word in made["text"]:
        return {"status": "ok", "measures": {"score": 1}}
    failure = {"class": "default", "reasons": [f"{word}이 빠졌습니다"]}
    return {"status": "ok", "measures": {"score": 0}, "failures": [failure]}


def main() -> None:
    job = json.load(sys.stdin)
    results = {}
    for run in job["runs"]:
        name = f"{job['tool']}-{run['item']['id']}"
        call = {**job, "runs": [run], "together": len(job["runs"])}
        with (HERE / f"{name}.calls").open("a", encoding="utf-8") as calls:
            calls.write(json.dumps(call) + "\n")
        while (HERE / f"{name}.hold").exists():
            time.sleep(0.01)
        results[run["run_id"]] = answer(job, run)
    json.dump({"results": results}, sys.stdout)


main()

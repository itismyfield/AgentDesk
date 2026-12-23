#!/usr/bin/env python3
import json
import pathlib
import sys
import time

HERE = pathlib.Path(__file__).resolve().parent


def answer(job: dict, run: dict) -> dict:
    if job["tool"] == "land":
        return {"status": "ok", "outputs": {"main": run["inputs"]["make"]["doc"]["value"]}}
    if job["tool"] == "lane":
        reasons = [reason for failure in run["feedback"] for reason in failure["reasons"]]
        return {"status": "ok", "outputs": {"doc": {"text": " ".join(["초안", *reasons])}}}
    word = job["with"].get("word", run["item"]["title"])
    if word in run["inputs"]["make"]["doc"]["value"]["text"]:
        return {"status": "ok", "measures": {"score": 1}}
    failure = {"class": "default", "reasons": [f"{word}이 빠졌습니다"]}
    return {"status": "ok", "measures": {"score": 0}, "failures": [failure]}


def main() -> None:
    job = json.load(sys.stdin)
    results = {}
    for run in job["runs"]:
        name = f"{job['tool']}-{run['item']['id']}"
        with (HERE / f"{name}.calls").open("a", encoding="utf-8") as calls:
            calls.write(json.dumps({**job, "runs": [run]}) + "\n")
        while (HERE / f"{name}.hold").exists():
            time.sleep(0.01)
        results[run["run_id"]] = answer(job, run)
    json.dump({"results": results}, sys.stdout)


main()

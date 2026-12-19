#!/usr/bin/env python3
"""Fill a Decision request's recommendation percents from gemini-decision, then ask it."""
import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

QUESTION = "사용자에게 추천할 선택지는 무엇인가?"


def decide_script(given: str | None) -> Path:
    if given or os.environ.get("GEMINI_DECISION_SCRIPT"):
        return Path(given or os.environ["GEMINI_DECISION_SCRIPT"])
    roots = [Path(__file__).resolve().parents[2]]
    roots += [Path.home() / at / "skills" for at in (".claude", ".codex", ".gemini/config")]
    scripts = [root / "gemini-decision" / "scripts" / "decide.py" for root in roots]
    return next((script for script in scripts if script.is_file()), scripts[0])


def percents(request: dict, script: Path, timeout: float) -> list[int] | None:
    options = request["options"]
    command = [sys.executable, str(script), "choice", QUESTION, "--timeout", str(timeout)]
    for number, option in enumerate(options, 1):
        command += ["--option", f"o{number}={option['label']}: {option.get('detail') or option['label']}"]
    text = f"{request['title']}\n\n{request.get('context', '')}"
    try:
        done = subprocess.run(
            command, input=text, capture_output=True, text=True, timeout=timeout * 3, check=True
        )
        chances = json.loads(done.stdout)["probabilities"]
        weights = [max(0.0, float(chances.get(f"o{n}", 0))) for n in range(1, len(options) + 1)]
        shares = [weight * 100 / sum(weights) for weight in weights]
        whole = [int(share) for share in shares]
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError, AttributeError,
            ZeroDivisionError, OverflowError) as error:
        print(f"decision_ask: no recommendation ({type(error).__name__})", file=sys.stderr)
        return None
    by_rest = sorted(range(len(shares)), key=lambda i: whole[i] - shares[i])
    for index in by_rest[: 100 - sum(whole)]:
        whole[index] += 1
    return whole


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--json-file", required=True, help="request JSON, or - for stdin")
    parser.add_argument("--decide", help="path of gemini-decision's decide.py")
    parser.add_argument("--agentdesk", default="agentdesk")
    parser.add_argument("--timeout", type=float, default=10.0)
    args = parser.parse_args()
    source = sys.stdin.read() if args.json_file == "-" else Path(args.json_file).read_text("utf-8")
    request = json.loads(source)
    found = percents(request, decide_script(args.decide), args.timeout)
    for index, option in enumerate(request["options"]):
        option.pop("recommendation_percent", None)
        if found:
            option["recommendation_percent"] = found[index]
    asked = subprocess.run(
        [args.agentdesk, "decision", "ask", "--json-file", "-"],
        input=json.dumps(request, ensure_ascii=False), text=True, check=False,
    )
    return asked.returncode


if __name__ == "__main__":
    sys.exit(main())

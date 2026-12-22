#!/usr/bin/env python3
"""Fill a Decision request's recommendation percents from gemini-decision, then ask it."""
from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from pathlib import Path

QUESTION = "사용자에게 추천할 선택지는 무엇인가?"
CONTEXT = {"what": "무슨 일인가", "state": "지금 어디까지", "why_now": "답을 기다리는 동안", "recommend": "추천"}
DETAIL = {"effect": "고르면", "cost": "비용·위험", "undo": "되돌리기", "next": "고른 직후"}
INTERNAL_NAME = re.compile(r"\bi\d{4,}-[\w-]+|#\d{3,}(?!\d)(?![ \t]*\([ \t]*[^\s()][^)\n]*\))")
ASKED_LIMIT = 1400


def prepare(spec: dict) -> dict:
    if not isinstance(spec, dict):
        raise ValueError("DECISION_SPEC_MISSING 요청은 JSON 객체여야 합니다")
    options = spec.get("options")
    options = options if isinstance(options, list) else []
    missing = [] if options else ["options"]
    internal = []

    def field(obj, key, prefix="", visible=True):
        value = obj.get(key) if isinstance(obj, dict) else None
        if not isinstance(value, str) or not value.strip():
            missing.append(prefix + key)
            return ""
        if visible and INTERNAL_NAME.search(value):
            internal.append(prefix + key)
        return value.strip()

    request = {key: spec[key] for key in ("provider_hint", "idempotency_key", "record_only", "images", "recipient") if key in spec}
    request.update(agent_id=field(spec, "agent_id", visible=False), ref=field(spec, "ref", visible=False))
    if spec.get("record_only") is not True or spec.get("target") is not None:
        request["target"] = {"channel_id": field(spec.get("target"), "channel_id", "target.", visible=False)}
    request.update(
        title=field(spec, "title"),
        context="\n\n".join(f"**{label}**\n{field(spec, key)}" for key, label in CONTEXT.items()),
        options=[],
    )
    for index, source in enumerate(options):
        prefix = f"options[{index}]."
        option = {
            "label": field(source, "label", prefix),
            "detail": "\n".join(f"- {label}: {field(source, key, prefix)}" for key, label in DETAIL.items()),
        }
        if isinstance(source, dict) and source.get("key") is not None:
            option["key"] = field(source, "key", prefix)
        request["options"].append(option)
    if missing:
        raise ValueError("DECISION_SPEC_MISSING " + " ".join(missing))
    if not 2 <= len(options) <= 5:
        raise ValueError("DECISION_OPTION_COUNT options: 선택지는 2~5개여야 합니다")
    if internal:
        raise ValueError("DECISION_INTERNAL_NAME " + " ".join(internal) + ": 조각 키를 풀어 쓰고 #번호(설명)을 사용하세요")
    names = [option[key] for option in request["options"] for key in ("label", "key") if key in option]
    if len(set(names)) != len(names) or any(re.fullmatch(r"[0-9]+번?", name) for name in names):
        raise ValueError("DECISION_OPTION_NAME label과 key는 번호가 아닌 서로 다른 이름이어야 합니다")
    texts = [request[key] for key in ("title", "context", "agent_id", "ref")]
    texts.extend(o[key] for o in request["options"] for key in ("label", "detail"))
    units = sum(len(text.encode("utf-16-le")) // 2 for text in texts)
    if units > ASKED_LIMIT:
        raise ValueError(f"DECISION_TOO_LONG {units}/{ASKED_LIMIT} UTF-16 단위")
    return request


def decide_script(given: str | None) -> Path:
    if given or os.environ.get("GEMINI_DECISION_SCRIPT"):
        return Path(given or os.environ["GEMINI_DECISION_SCRIPT"])
    roots = [Path.home() / at / "skills" for at in (".claude", ".codex", ".gemini/config")]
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
        stderr = getattr(error, "stderr", None) or ""
        if isinstance(stderr, bytes):
            stderr = stderr.decode(errors="replace")
        lines = stderr.rstrip().splitlines()
        detail = f": {lines[-1]}" if lines else ""
        print(f"decision_ask: no recommendation ({type(error).__name__}){detail}", file=sys.stderr)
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
    try:
        request = prepare(json.loads(source))
    except ValueError as error:
        parser.error(str(error))
    found = percents(request, decide_script(args.decide), args.timeout)
    if found:
        for option, percent in zip(request["options"], found):
            option["recommendation_percent"] = percent
    asked = subprocess.run(
        [args.agentdesk, "decision", "ask", "--json-file", "-"],
        input=json.dumps(request, ensure_ascii=False), text=True, check=False,
    )
    return asked.returncode


if __name__ == "__main__":
    sys.exit(main())

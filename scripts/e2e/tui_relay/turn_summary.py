"""Recognize only the bounded standalone terminal summaries emitted by O and Legacy."""

import re

_DURATION = r"(?:\d+시간 \d+분|\d+분(?: \d+초)?|\d+초)"
_PERCENT = r"(?:100|[1-9]?\d)"
_TIME = r"(?:[01]\d|2[0-3]):[0-5]\d"
_DAY_TIME = rf"(?:0[1-9]|1[0-2])/(?:0[1-9]|[12]\d|3[01]) {_TIME}"
_END = rf" \((?:{_TIME}|{_DAY_TIME})\)"
_CONTEXT = rf" · 📦 {_PERCENT}%"
_MODEL = r"[A-Za-z0-9](?:[A-Za-z0-9 ./+_:@\[\]-]{0,62}[A-Za-z0-9./+_:@\[\]-])?"
_EFFORT = r"[A-Za-z0-9-]{1,16}(?:, fast)?"
_MODEL_OR_EFFORT = rf" · (?:{_MODEL}(?: \({_EFFORT}\))?|{_EFFORT})"
_METADATA = rf"(?:{_MODEL_OR_EFFORT}(?:{_CONTEXT})?|{_CONTEXT})"
_FIVE_HOUR = rf"5h {_PERCENT}% \({_TIME}\)"
_WEEKLY = rf"7d {_PERCENT}% \({_DAY_TIME}\)"
_OLD_QUOTA = rf"(?: · {_FIVE_HOUR})?(?: · {_WEEKLY})?"
# Each reset reads (remaining, absolute); neighbours sharing a reset minute keep only the last one,
# so the lookbehind requires the line to end on a reset.
_LEFT = r"(?:[1-9]\d*d (?:1?\d|2[0-3])h|(?:1?\d|2[0-3])h [1-5]?\dm)"
_FIVE_WINDOW = rf"5h {_PERCENT}%(?: \({_LEFT}, {_TIME}\))?"
_WEEKLY_WINDOW = rf"7d {_PERCENT}%(?: \({_LEFT}, {_DAY_TIME}\))?"
_FABLE_WINDOW = f"Fable {_WEEKLY_WINDOW}"
_QUOTA_LINE = (
    rf"\n-# (?:{_FIVE_WINDOW}(?: · {_WEEKLY_WINDOW})?(?: · {_FABLE_WINDOW})?"
    rf"|{_WEEKLY_WINDOW}(?: · {_FABLE_WINDOW})?|{_FABLE_WINDOW})(?<=\))"
)

_RESTORED = r"(?:\n-# (?:\(최근 대화 [1-9]\d*개를 읽어들였습니다\)|최근 대화 [1-9]\d*개를 불러왔어요\. 따로 하실 일은 없어요\.))?"
_STOPPED = r"답변을 멈췄어요\. 따로 하실 일은 없어요\."
_INFO = rf"(?: · {_DURATION})?(?:{_END})?(?:{_MODEL_OR_EFFORT})?(?: · 사용량 {_PERCENT}%)?"
_NOTICE = rf"(?:답변 실행 실패(?:\n-# 작업 정보)?|중단했습니다\n{_STOPPED}){_INFO}"

# Retained Discord history may still have one-line summaries with inline quota.
_OLD = (
    rf"⏱️ {_DURATION}(?:{_CONTEXT})?{_OLD_QUOTA}"
    rf"|✅(?: 완료| {_DURATION}(?:{_CONTEXT})?|{_CONTEXT})"
    rf"|(?:⏹ 중단|⚠️ 오류)(?: · {_DURATION})?(?:{_CONTEXT})?"
)
_CURRENT = (
    rf"(?:(?:⏱️ {_DURATION}(?:{_END})?(?:{_METADATA})?|✅ 완료(?:{_END})?|✅(?:{_END})?{_METADATA})"
    rf"(?:{_QUOTA_LINE})?|{_NOTICE}|(?:⏹ 중단|⚠️ 오류)(?: · {_DURATION})?(?:{_END})?(?:{_METADATA})?){_RESTORED}"
)
TURN_SUMMARY_PATTERN = re.compile(
    rf"\A(?:-# (?:(?P<legacy>{_OLD})|{_CURRENT})|{_STOPPED}(?:\n-# 작업 정보{_INFO})?{_RESTORED})\Z"
)


def is_turn_summary(content: str) -> bool:
    if not isinstance(content, str):
        return False
    match = TURN_SUMMARY_PATTERN.fullmatch(content)
    if match is None:
        return False
    if match.group("legacy") is None:
        limit = 256
    else:
        limit = 128 if content.startswith("-# ⏱️ ") else 80
    return len(content.encode("utf-16-le", "surrogatepass")) // 2 <= limit


def turn_summary_body(message: dict) -> str | None:
    content = message.get("content")
    embeds = message.get("embeds") or []
    if not content and len(embeds) == 1 and embeds[0].get("color") == 0x3498DB and embeds[0].get("title"):
        content = embeds[0].get("description")
    return content if is_turn_summary(content) else None

import re
from typing import Any


_OPERATIONAL_ALERT_ORIGIN = "[origin=operational_alert]"
_HIDDEN_OPERATIONAL_ALERT_ORIGIN = "".join(
    "\u200c" if bit == "1" else "\u200b"
    for byte in _OPERATIONAL_ALERT_ORIGIN.encode() for bit in f"{byte:08b}"
)


def strip_operational_alert_origin(body: str) -> tuple[str, bool]:
    prefix = "-# " if body.startswith("-# ") else ""
    content = body[len(prefix):]
    for origin in (_OPERATIONAL_ALERT_ORIGIN, _HIDDEN_OPERATIONAL_ALERT_ORIGIN):
        if content.startswith(origin):
            return prefix + content[len(origin):].lstrip(), True
    return body, False


def diagnostic_text(body: str) -> str:
    return re.sub(r"[\u200b-\u200f\u2060-\u2064\ufeff]", "", body)


def visible_message(message: dict[str, Any]) -> dict[str, Any]:
    if message.get("content", "") != "":
        return message
    embeds = message.get("embeds")
    if not isinstance(embeds, list) or len(embeds) != 1:
        return message
    card = embeds[0]
    if (
        isinstance(card, dict)
        and isinstance(card.get("title"), str)
        and isinstance(card.get("color"), int)
        and card["color"] == 0x3498DB
        and card.get("type") in (None, "rich")
        and isinstance(card.get("description"), str)
    ):
        return {**message, "content": card["description"]}
    return message


def visible_messages(messages: list[dict[str, Any]]) -> list[dict[str, Any]]:
    return [visible_message(message) for message in messages]

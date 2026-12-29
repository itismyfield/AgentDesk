from typing import Any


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

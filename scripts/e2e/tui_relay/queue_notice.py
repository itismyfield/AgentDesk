"""Queue acknowledgements may repeat once for each referenced input."""

from typing import Any

QUEUE_NOTICE = "큐에 들어갔습니다"


def duplicate_content_key(message: dict[str, Any], body: str) -> tuple[str, str]:
    reference_id = ""
    if body in (
        QUEUE_NOTICE,
        "글을 보관했어요. 준비되면 자동으로 전달해요. 따로 하실 일은 없어요.",
        "글을 보관했어요. 작업 창에서 질문에 답하면 자동으로 전달해요.",
        "글을 보관했어요. 작업 창에서 질문에 답하면 글을 자동으로 전달해요.",
    ):
        reference_id = str(
            (message.get("message_reference") or {}).get("message_id")
            or (message.get("referenced_message") or {}).get("id")
            or ""
        )
    return body, reference_id

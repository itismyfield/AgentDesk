from __future__ import annotations

import time

from .discord import TransportRetry


class ObservationError(RuntimeError):
    pass


def _snowflake(value: object) -> int:
    raw = str(value)
    if not raw.isascii() or not raw.isdecimal() or int(raw) <= 0:
        raise ObservationError("Discord observation has no numeric message or author ID")
    return int(raw)


def read_anchor(client, channel_id: str) -> str | None:
    rows = client.fetch_messages(channel_id, limit=1)
    return str(max(_snowflake(row.get("id")) for row in rows)) if rows else None


def handoff_args(ctx, body, expect_reply, *, start=False):
    argv = [
        "send-to-agent", "--from", ctx.from_agent, "--to", ctx.to_agent,
        "--channel-kind", ctx.channel_kind, "--message", body, "--expect-reply",
        str(expect_reply).lower(),
    ]
    return [*argv, "--start-turn"] if start else argv


def handoff_content(from_id: str, to_id: str, message: str, expect_reply: bool) -> str:
    quoted = message.replace("\n", "\n> ")
    prefix = f"↪ {from_id} → {to_id} · 요청\n\n> {quoted}\n\n──────────\n"
    if expect_reply:
        return prefix + (
            f"📨 **회신 필수 계약**: 이 핸드오프는 회신을 요구합니다. 작업/검토를 마치면 결과·결론을 요청자 `{from_id}`에게 반드시 회신하세요. "
            f'회신은 `agentdesk send-to-agent --from <self> --to {from_id} --message "..." --expect-reply false` '
            "로 보냅니다(현재 요청의 callback 정보·채널 규칙 우선)."
        )
    return prefix + (
        "📭 **회신 불필요 계약**: 이 핸드오프는 회신을 요구하지 않습니다. "
        "별도 보고 없이 처리하세요(중대한 이슈를 발견한 경우에만 자율적으로 회신)."
    )


def long_content(marker: str) -> str:
    return "\n".join(f"{marker} {line:02d} 가나다 ABCDEFGHIJKLMNOPQRSTUVWXYZ" for line in range(64))


def observe_posts(
    client,
    *,
    channel_id: str,
    after_id: str | None,
    marker: str,
    bot_id: str,
    receipt_id: str,
    content: str,
    chunked: bool = False,
    timeout_s: float = 40.0,
    quiet_s: float = 3.0,
) -> dict:
    anchor = _snowflake(after_id) if after_id is not None else 0
    receipt = _snowflake(receipt_id)
    if receipt <= anchor:
        raise ObservationError("CLI receipt precedes the Discord observation window")
    expected_bot = _snowflake(bot_id)
    retry = TransportRetry()
    observed = {}
    stable_since = None
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        rows = retry.fetch(lambda: client.fetch_messages(channel_id, after_id=after_id, limit=100))
        if rows is None:
            time.sleep(min(0.5, max(0.0, deadline - time.monotonic())))
            continue
        if len(rows) >= 100:
            raise ObservationError("Discord observation window filled before duplicate checks completed")
        for row in rows:
            mid = _snowflake(row.get("id"))
            if mid <= anchor:
                continue
            body = row.get("content") or ""
            author = row.get("author") or {}
            if mid != receipt and (
                marker not in body or (str(author.get("id")) != str(bot_id) and not (
                    body.startswith(marker) or body.startswith(content.split("\n", 1)[0])
                ))
            ):
                continue
            if str(row.get("channel_id")) != str(channel_id):
                raise ObservationError("marked Discord post belongs to a different channel")
            if _snowflake(author.get("id")) != expected_bot or author.get("bot") is not True:
                raise ObservationError("marked Discord post has the wrong bot author")
            if row.get("attachments") or row.get("mentions") or row.get("mention_roles") or row.get("mention_everyone"):
                raise ObservationError("marked Discord post includes unexpected attachment or mentions")
            if mid in observed and observed[mid] != body:
                raise ObservationError("marked Discord post was edited while being observed")
            observed[mid] = body
        ids = sorted(observed)
        parts = [observed[mid] for mid in ids]
        if chunked:
            if any(not part or len(part.encode("utf-16-le")) // 2 > 2000 for part in parts):
                raise ObservationError("invalid length in Discord chunk")
            joined = "\n".join(parts)
            matched = len(ids) > 1 and ids[-1] == receipt and joined == content
            if len(joined) >= len(content) and not matched:
                raise ObservationError("Discord chunks are duplicated, unordered, changed, or missing their receipt")
        else:
            matched = ids == [receipt] and parts == [content]
            if len(ids) > 1 or receipt in ids and not matched:
                raise ObservationError("Discord handoff is duplicated or does not match the expected body")
        if matched:
            now = time.monotonic()
            if stable_since is None:
                stable_since = now
            if now - stable_since >= quiet_s:
                return {
                    "message_ids": [str(mid) for mid in ids],
                    "bot_id": str(expected_bot),
                    "channel_id": str(channel_id),
                    "body_matches": True,
                }
        time.sleep(min(0.5, max(0.0, deadline - time.monotonic())))
    retry.raise_if_unobserved([])
    raise ObservationError("expected complete Discord posts were not observed before timeout")

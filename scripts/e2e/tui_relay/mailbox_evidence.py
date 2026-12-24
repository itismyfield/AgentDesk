from __future__ import annotations

from typing import Any

from . import assertions, health_readiness

IDLE_MAILBOX_STATUSES = {"", "idle", "none"}
IDLE_RELAY_STALL_STATES = {"", "healthy"}


def _as_nonnegative_int(value: Any) -> int:
    if isinstance(value, bool):
        return int(value)
    if isinstance(value, int):
        return max(value, 0)
    if isinstance(value, str) and value.isdigit():
        return int(value)
    return 0


def _truthy_identity(value: Any) -> bool:
    if value is None or value is False:
        return False
    if isinstance(value, (int, float)) and value == 0:
        return False
    if isinstance(value, str) and value.strip() in {"", "0", "none", "null"}:
        return False
    return True


def _mailbox_channel_id(mailbox: dict[str, Any]) -> str:
    value = mailbox.get("channel_id") or mailbox.get("channelId")
    return str(value or "")


def _mailbox_provider(mailbox: dict[str, Any]) -> str:
    return str(mailbox.get("provider") or mailbox.get("session_provider") or "").lower()


def observed_target_mailbox(payload, channel, provider):
    target = health_readiness.channel_id(channel)
    boxes = payload.get("mailboxes")
    failures = payload.get("mailbox_observation_failures", [])
    if target is None or not isinstance(boxes, list) or not isinstance(failures, list):
        raise assertions.AssertionError("target mailbox observation unavailable")

    def owner(row):
        key = health_readiness.channel_id(_mailbox_channel_id(row)) if isinstance(row, dict) else None
        if key is None:
            raise assertions.AssertionError("mailbox channel unavailable")
        return key

    if any(owner(failure) == target and failure.get("provider") in (None, provider) for failure in failures):
        raise assertions.AssertionError("target mailbox observation failed")
    owned = [box for box in boxes if owner(box) == target]
    matches = [box for box in owned if _mailbox_provider(box) == provider]
    if len(matches) > 1 or any(not _mailbox_provider(box) for box in owned):
        raise assertions.AssertionError("target mailbox incomplete or ambiguous")
    return matches[0] if matches else None


def _relay_health(mailbox: dict[str, Any]) -> dict[str, Any]:
    relay = mailbox.get("relay_health")
    return relay if isinstance(relay, dict) else {}


def _mailbox_busy_reasons(mailbox: dict[str, Any]) -> list[str]:
    reasons: list[str] = []
    relay = _relay_health(mailbox)

    status = str(mailbox.get("agent_turn_status") or "").lower()
    if status not in IDLE_MAILBOX_STATUSES:
        reasons.append(f"agent_turn_status={status}")
    if mailbox.get("has_cancel_token") is True:
        reasons.append("has_cancel_token=true")
    if _as_nonnegative_int(mailbox.get("queue_depth")) > 0:
        reasons.append(f"queue_depth={mailbox.get('queue_depth')}")
    if mailbox.get("queue_holds_input") is True:
        reasons.append("queue_holds_input=true")
    if mailbox.get("recovery_started") is True:
        reasons.append("recovery_started=true")
    if mailbox.get("active_dispatch_present") is True:
        reasons.append("active_dispatch_present=true")
    if _truthy_identity(mailbox.get("active_user_message_id")):
        reasons.append(f"active_user_message_id={mailbox.get('active_user_message_id')}")

    relay_active_turn = str(relay.get("active_turn") or "").lower()
    if relay_active_turn not in {"", "none"}:
        reasons.append(f"relay_health.active_turn={relay_active_turn}")
    if relay.get("delivery_active") is True:
        reasons.append("relay_health.delivery_active=true")
    if relay.get("mailbox_has_cancel_token") is True:
        reasons.append("relay_health.mailbox_has_cancel_token=true")
    if _truthy_identity(relay.get("mailbox_active_user_msg_id")):
        reasons.append(
            f"relay_health.mailbox_active_user_msg_id={relay.get('mailbox_active_user_msg_id')}"
        )
    if _as_nonnegative_int(relay.get("queue_depth")) > 0:
        reasons.append(f"relay_health.queue_depth={relay.get('queue_depth')}")
    if _truthy_identity(relay.get("pending_discord_callback_msg_id")):
        reasons.append(
            "relay_health.pending_discord_callback_msg_id="
            f"{relay.get('pending_discord_callback_msg_id')}"
        )
    if relay.get("pending_thread_proof") is True:
        reasons.append("relay_health.pending_thread_proof=true")
    if relay.get("stale_thread_proof") is True:
        reasons.append("relay_health.stale_thread_proof=true")
    if relay.get("desynced") is True:
        reasons.append("relay_health.desynced=true")

    stall_state = str(mailbox.get("relay_stall_state") or "").lower()
    if stall_state not in IDLE_RELAY_STALL_STATES:
        reasons.append(f"relay_stall_state={stall_state}")
    return reasons


def _mailbox_idle_evidence(mailbox: dict[str, Any]) -> dict[str, Any]:
    """Capture the /api/health/detail idle fields a regression like #2935 watches.

    Returned verbatim into ``post_scenario_idle`` so a scenario report carries the
    explicit proof that the tested mailbox released — agent_turn_status idle,
    queue_depth 0, no cancel token, no active user message, and
    no stale queued placeholder / pending discord callback — instead of only the
    derived ``status: idle`` verdict.
    """

    relay = _relay_health(mailbox)
    return {
        "agent_turn_status": mailbox.get("agent_turn_status"),
        "queue_depth": mailbox.get("queue_depth"),
        "queue_holds_input": mailbox.get("queue_holds_input"),
        "has_cancel_token": mailbox.get("has_cancel_token"),
        "active_user_message_id": mailbox.get("active_user_message_id"),
        "active_dispatch_present": mailbox.get("active_dispatch_present"),
        "relay_stall_state": mailbox.get("relay_stall_state"),
        "relay_health": {
            "active_turn": relay.get("active_turn"),
            "delivery_active": relay.get("delivery_active"),
            "queue_depth": relay.get("queue_depth"),
            "mailbox_has_cancel_token": relay.get("mailbox_has_cancel_token"),
            "pending_discord_callback_msg_id": relay.get(
                "pending_discord_callback_msg_id"
            ),
        },
    }

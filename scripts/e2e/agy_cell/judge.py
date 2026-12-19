"""E-65 verdicts from observed Discord bodies, completion footers and execution identities.

A verdict is PASS only when every required piece of evidence was observed; a missing
observation is a reason, never a silent success.
"""
from dataclasses import dataclass, field
import re
from typing import Optional, Union

LATE_WINDOW_S = 5.0
# The relay's one-shot fresh-session line (session_panel.rs `SessionPanelKind::Fresh`) on a turn's first body.
SESSION_BANNER = re.compile(r"🆕 새 세션 시작(?: \(최근 대화 \d+개를 읽어들였습니다\))?\n+")


def long_lines(run):
    """The exact long answer E-65 asks for: start marker, 55 numbered lines, end marker."""
    return [f"START-{run}", *(f"{n:02d} " + "0123456789" * 8 for n in range(1, 56)), f"END-{run}"]


def split_footer(content, footer_prefix):
    """Return (body without trailing `-# ` chrome lines, whether a completion footer was among them)."""
    lines = content.rstrip("\n").split("\n")
    footer = False
    while lines and lines[-1].startswith("-# "):
        footer = footer or lines[-1].startswith(footer_prefix)
        lines.pop()
    return "\n".join(lines), footer


@dataclass
class Turn:
    kind: str
    expected: object
    input_id: str
    footer_prefix: str
    bodies: dict = field(default_factory=dict)
    done_at: float = None
    identity: dict = None
    idle_at: float = None
    session: str = None
    observed_until: float = None
    timed_out: bool = False
    guid: str = None
    acp: Optional[Union[dict, str]] = None
    after: str = None

    def observe(self, row, now):
        """Fold one provider-authored row; an edit of the same ID replaces its body."""
        body, footer = split_footer(row.get("content") or "", self.footer_prefix)
        if footer and self.done_at is None:
            self.done_at = now
        if not body.strip():
            return
        current = self.bodies.get(row["id"])
        if current is None:
            self.bodies[row["id"]] = {"content": body, "first_seen": now, "changed": now}
        elif current["content"] != body:
            current.update(content=body, changed=now)

    def terminal(self):
        return (self.done_at is not None and self.identity is not None and self.idle_at is not None
                and (self.guid is None or isinstance(self.acp, dict)))

    def ordered(self):
        """Bodies by message ID; only the first may carry the fresh-session banner, which is not answer text."""
        bodies = [dict(self.bodies[key]) for key in sorted(self.bodies, key=int)]
        if bodies and (banner := SESSION_BANNER.match(bodies[0]["content"])):
            bodies[0]["content"] = bodies[0]["content"][banner.end():]
            if not bodies[0]["content"].strip():
                bodies.pop(0)
        return bodies


@dataclass
class StopTurn(Turn):
    proof: dict = None
    log_id: str = None
    phase: str = "pending"
    attempted: bool = False
    command_id: str = None
    settled: bool = False
    consumed: bool = False
    quiet_since: float = None
    failed_footer: str = None
    rejected: bool = False

    def confirmed(self):
        return (not self.rejected and self.consumed and self.phase == "cancelled" and self.acp == "Failed"
                and self.settled and self.idle_at is not None and self.failed_footer is not None
                and self.done_at is None)

    def terminal(self):
        return (not self.timed_out and self.confirmed() and self.quiet_since is not None
                and self.observed_until >= self.quiet_since + LATE_WINDOW_S)

    def reasons(self):
        return [name for name, missing in (
            ("stop_not_sent", not self.attempted),
            ("stop_send_unconfirmed", self.attempted and self.command_id is None),
            ("stop_command_not_consumed", not self.consumed),
            ("stop_command_rejected", self.rejected),
            ("stop_not_cancelled", self.phase != "cancelled" or self.acp != "Failed"),
            ("mailbox_not_idle", self.idle_at is None),
            ("stop_not_settled", not self.settled),
            ("failed_footer_unobserved", self.failed_footer is None),
            ("unexpected_completion_footer", self.done_at is not None or isinstance(self.acp, dict)),
            ("timeout", self.timed_out),
        ) if missing]


@dataclass
class RestartTurn(Turn):
    proof: dict = None
    steering: str = None
    steered: bool = False
    restarted: dict = None
    verified_posts: bool = False

    def observe(self, row, now):
        super().observe(row, now)
        content = row.get("content") or ""
        if self.done_at is None and any(line.startswith("-# ✅") for line in content.splitlines()):
            self.done_at = now


def judge_turn(turn, last):
    if isinstance(turn, StopTurn):
        return turn.reasons()
    reasons = []
    if turn.timed_out:
        reasons.append("timeout")
    if turn.done_at is None:
        reasons.append("no_completion_footer")
    if turn.identity is None or str(turn.identity.get("user_message_id")) != turn.input_id:
        reasons.append("turn_identity_unobserved")
    if turn.idle_at is None:
        reasons.append("mailbox_not_idle")
    if turn.guid is not None:
        if turn.acp == "Failed":
            reasons.append("acp_terminal_failed")
        elif turn.acp is None:
            reasons.append("acp_evidence_missing")
        else:
            body = turn.acp["body"]
            observed = body.strip() if turn.kind in ("short", "restart_resume") else [line for line in body.splitlines() if line.strip()]
            if observed != turn.expected:
                reasons.append("acp_body_mismatch")
    bodies = turn.ordered()
    contents = [body["content"] for body in bodies]
    if len(set(contents)) != len(contents):
        reasons.append("duplicate_body")
    if turn.done_at is not None:
        if any(body["first_seen"] > turn.done_at for body in bodies):
            reasons.append("late_body")
        if last and (turn.observed_until is None or turn.observed_until < turn.done_at + LATE_WINDOW_S):
            reasons.append("late_window_unobserved")
    if turn.kind in ("short", "restart_resume"):
        if [content.strip() for content in contents] != [turn.expected]:
            reasons.append("short_body_mismatch")
        return reasons
    if len(bodies) < 3:
        reasons.append("not_split_into_three")
    elif turn.done_at is None or any(body["first_seen"] >= turn.done_at or body["changed"] > turn.done_at
                                     for body in bodies[:2]):
        reasons.append("early_fragments_not_fixed")
    lines = [line for line in "\n".join(contents).split("\n") if line.strip()]
    if lines != turn.expected:
        reasons.append("reassembly_mismatch")
    return reasons


def verdict(turns, health_nonce_before, health_nonce_after):
    """Combine the T1 → L → T2 turns into one E-65 result."""
    reasons = {}
    for index, (name, turn) in enumerate(turns):
        found = judge_turn(turn, last=name in ("T2", "restart_resume") or index == len(turns) - 1)
        if found:
            reasons[name] = found
    for index, (name, turn) in enumerate(turns):
        if isinstance(turn, RestartTurn):
            if not turn.steered:
                reasons.setdefault("input_while_busy", []).append("same_turn_steering_write_unobserved")
            if turn.restarted is None:
                reasons.setdefault(name, []).append("owned_restart_unobserved")
            if not turn.verified_posts:
                reasons.setdefault(name, []).append("exactly_once_completion_unverified")
            followup = turns[index + 1] if index + 1 < len(turns) else (None, None)
            if (followup[0] != "restart_followup" or "restart_followup" in reasons
                    or not followup[1].terminal() or turn.session is None or followup[1].session != turn.session):
                reasons.setdefault(name, []).append("restart_followup_not_continued")
        if not isinstance(turn, StopTurn):
            continue
        if index + 1 >= len(turns) or turns[index + 1][0] != "stop_followup" or not turns[index + 1][1].identity:
            reasons.setdefault(name, []).append("followup_not_started")
        else:
            followup = turns[index + 1][1]
            if ("stop_followup" in reasons or not followup.terminal() or not followup.identity.get("turn_nonce")
                    or any(prior.identity and prior.identity.get("turn_nonce") == followup.identity["turn_nonce"]
                           for _, prior in turns[:index + 1])):
                reasons.setdefault(name, []).append("followup_not_completed")
    nonces = [turn.identity.get("turn_nonce") for _, turn in turns if turn.identity]
    if len(nonces) != len(turns) or len(set(nonces)) != len(nonces):
        reasons.setdefault("scenario", []).append("turn_ids_not_distinct")
    sessions = {turn.session for name, turn in turns if name in ("T1", "L", "T2")}
    if None in sessions or len(sessions) != 1:
        reasons.setdefault("scenario", []).append("conversation_not_continued")
    if health_nonce_before is None or health_nonce_before != health_nonce_after:
        reasons.setdefault("scenario", []).append("instance_restarted_or_unobserved")
    acp = any(turn.guid is not None for _, turn in turns)
    return {"status": "FAIL" if reasons else "PASS", "reasons": reasons, "tool_observation": "unobserved",
            "output_path": "acp" if acp else "legacy"}

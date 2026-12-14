import re
import sys
from pathlib import Path

from rust_production import _production_text
from test_only_module_skip_pin import is_basename_test_file, validated_scan_files

INTAKE = "src/services/discord/router/message_handler/intake_turn.rs"
TURN_START = "src/services/discord/router/turn_start.rs"
CUTOVER = "src/services/tui_o/cutover.rs"
CODEX_IDLE_ROLLOUT = "src/services/discord/tui_prompt_relay/codex_idle_rollout.rs"
CLAUDE_IDLE_RUNTIME = "src/services/discord/tui_prompt_relay/claude_idle_runtime.rs"
CLAIMS = "src/services/tui_o/cutover/channel_gate.rs"
ADOPTION = "src/services/tui_o/channel_policy/adoption.rs"
MARK_OWNERS = {
    INTAKE: ["handle_text_message:admit"],
    CUTOVER: ["admit_codex_first:mark"],
    "src/services/discord/queue_io/input_owner/ingress.rs": ["admit_raw:mark"],
}
ORDER = {
    INTAKE: ("handle_text_message", (
        "log_session_strategy_diagnostic", "admit_codex_first", "provider_spawn",
        "provider_dispatch::execute", "spawn_turn_bridge",
    )),
    TURN_START: ("log_session_strategy_diagnostic", ("spawn_blocking",)),
    CUTOVER: ("admit_codex_first", ("with_live_admission", "with_channels", "output_candidate", "admit_first")),
}
RAW_CLAIM_OWNERS = {
    "src/services/tui_o/cutover/channel_gate.rs": {"reserve_body", "decide_with_snapshot"},
    "src/services/tui_o/channel_policy/adoption.rs": {"claim_body"},
    CUTOVER: {"<module>", "claim_for_placement"},
    "src/services/tui_o/writer/host/managed_start.rs": {"start_managed"},
    "src/services/discord/health/recovery.rs": {"maybe_recover_completed_stale_leak"},
}
METHOD = r"claim(?:_body(?:_from)?)?"
RAW_CLAIM = rf"\bo_owns_tui_output(?:_for_channel_tmux|_for_channel|_for_tmux_session|_with)?(?:_reserving)?\b|\bcandidate\s*\.\s*{METHOD}\s*\("
DIRECT_CLAIM = re.compile(RAW_CLAIM)
LOCAL_DIRECT_CLAIM = re.compile(rf"{RAW_CLAIM}|\.\s*{METHOD}\s*\(|::\s*{METHOD}\b")
MARKS = {
    "admit": re.compile(r"\b(?:mark_codex_turn_admitted|admit_codex_first)\b"),
    "mark": re.compile(r"\.\s*(?:mark_turn_admitted|admit_first)\s*\(|::\s*(?:mark_turn_admitted|admit_first)\b"),
}
PROVIDER_SPAWN = r"\bspawn_blocking\s*\(\s*move\s*\|\|\s*\{\s*let\s+mut\s+first_admission\b"
FUNCTION = re.compile(r"\bfn\s+(\w+)")
BODY_START = re.compile(r"[{;]")
CANDIDATE = re.compile(r"o_owns_tui_output|\bclaim(?:_body(?:_from)?)?\b|admit_codex_first|mark_codex_turn_admitted|mark_turn_admitted|admit_first")


def function_spans(text):
    ends, openings = {}, []
    for brace in re.finditer(r"[{}]", text):
        if brace.group() == "{":
            openings.append(brace.start())
        elif openings:
            ends[openings.pop()] = brace.start()
    for match in FUNCTION.finditer(text):
        if start := BODY_START.search(text, match.end()):
            if start.start() in ends:
                yield match[1], start.start(), ends[start.start()]


def sites(text, spans, pattern):
    definitions = {match.start(1) for match in FUNCTION.finditer(text)}
    for match in pattern.finditer(text):
        pos = match.start()
        if pos in definitions:
            continue
        parents = [span for span in spans if span[1] < pos < span[2]]
        yield pos, max(parents, key=lambda span: span[1])[0] if parents else "<module>"


def named_body(text, spans, fn):
    matches = [text[start + 1:end] for name, start, end in spans if name == fn]
    return matches[0] if len(matches) == 1 else ""


def producer_order(text, spans, names):
    return [site for _, site in sorted(
        (position, f"{owner}:{name}")
        for name in names
        for position, owner in sites(text, spans, re.compile(rf"\b{name}\s*\("))
    )]


def custody_problems(path, text, spans):
    if path == CODEX_IDLE_ROLLOUT:
        names = ("recover_idle_partial_response", "run_codex_idle_response_tail")
        owner = "replay_and_relay_codex_sources"
        if producer_order(text, spans, names) != [f"{owner}:{name}" for name in names]:
            yield "Codex idle producers must retain only the witnessed recovery and ownerless intake"
    if path == CLAUDE_IDLE_RUNTIME:
        names = ("spawn_claude_idle_response_tail_once", "recover_idle_partial_response")
        owner = "relay_legacy_claude_bodies"
        retained, marker, fresh = named_body(text, spans, owner).partition("ClaudeIdleTranscriptScan::Prompt")
        if not marker or any(re.search(rf"\b{name}\s*\(", fresh) for name in names):
            yield "Claude periodic idle cannot start a body producer on the fresh prompt path"
        if (producer_order(text, spans, names) != [f"{owner}:{name}" for name in names]
                or not re.search(r"\bresume_unpublished\s*\(", retained)):
            yield "Claude periodic idle must retain the unpublished and pinned recovery paths"


def claim_problems(path, text, spans):
    def compact(name):
        return re.sub(r"\s+", "", named_body(text, spans, name))

    if path == CLAIMS:
        decide = compact("decide_with_snapshot")
        if not all(token in decide for token in (
            "ifsnapshot.channels().is_empty(){returnoutside_selection(snapshot,channel_id,ClaimReason::EmptySelection);}",
            "if!snapshot.channels().contains(&channel_id){returnoutside_selection(snapshot,channel_id,ClaimReason::NonMember);}",
            "letSome(candidate)=snapshot.candidate(channel_id)else{returnOk(legacy(ClaimReason::NoCandidate));};",
            "execution.permit.is_err(){ClaimReason::OwnedHeld}",
            "Some(origin)=>candidate.claim_body_from(channel_id,origin)",
        )):
            yield "claim gate reasons no longer follow the actual decision branches"
        held = compact("claim_then_send_held_at")
        if not all(token in held for token in (
            "claim.check_body_site(Some(site))?",
            "letclaimed=reserve_body(claim)?;",
            "BodyTransport{_send:claimed.send,",
            "returnOk((BodySend::OwnedByO,context));",
            "letsent=send().await;",
            "Ok((BodySend::Sent(sent),context))",
        )) or re.search(r"\b(?:tokio|task_supervisor|thread)\s*::\s*spawn|\bspawn_blocking\s*\(", text):
            yield "the same held claim must cover the full inline transport"
    if path == ADOPTION:
        take = compact("take")
        claim = compact("claim_body_from")
        reason = compact("claim_reason")
        if (not all(token in take for token in (
                "letmutstate=self.lock();letreason=state.claim_reason();",
                "if*state==Adoption::Pending{*state=Adoption::Released;", "(state,reason)"))
                or not all(token in claim for token in (
                    "let(state,reason)=self.take(channel);letowned=state.owned();",
                    "self.sends.started.fetch_add(1,Ordering::SeqCst)",
                    "drop(state);BodyClaimed{owned,send,reason,}"))
                or not all(f"Self::{state}=>ClaimReason::{value}" in reason for state, value in (
                    ("Pending", "PendingReleased"), ("Released", "Released"), ("Deferred", "Deferred"),
                    ("Committed", "OwnedByO"), ("Held", "OwnedHeld")))):
            yield "claim reason and send must be decided under the same adoption lock"


def source_problems(path, text):
    spans = tuple(function_spans(text))
    yield from custody_problems(path, text, spans)
    yield from claim_problems(path, text, spans)
    if path in ORDER:
        owner, tokens = ORDER[path]
        spans_for_owner = [text[start:end] for name, start, end in spans if name == owner]
        if len(spans_for_owner) != 1:
            yield f"turn admission: {path} needs one production fn {owner}"
        else:
            positions = []
            for token in tokens:
                pattern = PROVIDER_SPAWN if token == "provider_spawn" else (
                    r"\b" + r"\s*::\s*".join(map(re.escape, token.split("::"))) + r"\b"
                )
                matches = list(re.finditer(pattern, spans_for_owner[0]))
                if len(matches) != 1:
                    yield f"turn admission: {path} {owner} has {len(matches)}x {token}, expected 1x"
                else:
                    positions.append(matches[0].start())
            if len(positions) == len(tokens) and positions != sorted(positions):
                yield f"turn admission: {path} {owner} must order {' -> '.join(tokens)}"
    marks = [mark for _, mark in sorted(
        (pos, f"{owner}:{kind}")
        for kind, pattern in MARKS.items() for pos, owner in sites(text, spans, pattern)
    )]
    if marks != MARK_OWNERS.get(path, []):
        yield f"turn mark sites: {path} has {marks}, expected {MARK_OWNERS.get(path, [])}"
    pattern = LOCAL_DIRECT_CLAIM if path.startswith("src/services/tui_o/") else DIRECT_CLAIM
    raw = {owner for _, owner in sites(text, spans, pattern)}
    allowed = RAW_CLAIM_OWNERS.get(path, set())
    for owner in sorted(raw - allowed):
        yield f"raw claim: {path} claims in {owner} outside the allowed owners"
    for owner in sorted(allowed - raw):
        yield f"raw claim: stale owner {path} {owner}"


def main():
    root = Path(__file__).resolve().parent.parent
    files, skipped = validated_scan_files(root, Path("src"), is_basename_test_file)
    required = ORDER.keys() | MARK_OWNERS.keys() | RAW_CLAIM_OWNERS.keys() | {CODEX_IDLE_ROLLOUT, CLAUDE_IDLE_RUNTIME}
    for path in files:
        if path in skipped:
            continue
        relative = path.relative_to(root).as_posix()
        if relative in required or CANDIDATE.search(path.read_text(encoding="utf-8")):
            required.discard(relative)
            errors = list(source_problems(relative, _production_text(path)))
            if errors:
                print("\n".join(errors), file=sys.stderr)
                return 1
    if required:
        print(f"missing production files: {', '.join(sorted(required))}", file=sys.stderr)
        return 1
    print("TUI O admission order and direct claims OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())

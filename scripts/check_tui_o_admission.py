import re
import sys
from pathlib import Path

from rust_production import _production_text
from test_only_module_skip_pin import is_basename_test_file, validated_scan_files

CUTOVER = "src/services/tui_o/cutover.rs"
IDLE_RELAY_SOURCES = {
    "src/services/discord/tui_prompt_relay.rs",
    "src/services/discord/tui_prompt_relay/claude_idle_runtime.rs",
    "src/services/discord/tui_prompt_relay/codex_idle_rollout.rs",
}
RETIRED_IDLE_PRODUCER = re.compile(
    r"\b(?:run_codex_idle_response_tail|spawn_claude_idle_response_tail_once"
    r"|maybe_spawn_claude_idle_response_tail|resume_unpublished|idle_tail_tool_opens|recover_idle_partial_response"
    r"|relay_claude_inputs|replay_codex_inputs)\b"
)
RAW_CLAIM_OWNERS = {
    CUTOVER: {"claim_for_placement"},
    "src/services/tui_o/writer/host/managed_start.rs": {"start_managed"},
}
METHOD = r"claim(?:_body(?:_from)?)?"
RAW_CLAIM = rf"\bo_owns_tui_output(?:_for_channel_tmux|_for_channel|_for_tmux_session|_with)?(?:_reserving)?\b|\bcandidate\s*\.\s*{METHOD}\s*\("
DIRECT_CLAIM = re.compile(RAW_CLAIM)
LOCAL_DIRECT_CLAIM = re.compile(rf"{RAW_CLAIM}|\.\s*{METHOD}\s*\(|::\s*{METHOD}\b")
FUNCTION = re.compile(r"\bfn\s+(\w+)")
BODY_START = re.compile(r"[{;]")
CANDIDATE = re.compile(r"o_owns_tui_output|\bclaim(?:_body(?:_from)?)?\b")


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


def custody_problems(path, text):
    if path in IDLE_RELAY_SOURCES and (retired := RETIRED_IDLE_PRODUCER.search(text)):
        yield f"{path}: retired idle producer {retired[0]} restored"


def source_problems(path, text):
    spans = tuple(function_spans(text))
    yield from custody_problems(path, text)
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
    required = RAW_CLAIM_OWNERS.keys() | IDLE_RELAY_SOURCES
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
    print("TUI O direct claims OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())

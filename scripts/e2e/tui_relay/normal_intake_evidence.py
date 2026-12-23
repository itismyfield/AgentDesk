"""Native transcript row readers and completion ownership."""

from . import assertions


def tool_result(row):
    """A user row carrying a tool_result block is the same turn's tool output, never new input."""
    blocks = row.get("message", {}).get("content", [])
    return isinstance(blocks, list) and any(
        isinstance(b, dict) and b.get("type") == "tool_result" for b in blocks)


def content(row):
    value = row.get("message", {}).get("content", [])
    return value if isinstance(value, str) else "\n".join(
        b.get("text", "") for b in value if isinstance(b, dict) and b.get("type") == "text")


def completion_candidates(sub):
    return {str(row["id"]) for row in assertions._raw_assertion_messages(sub)
            if any(p.search(row.get("content", "")) for p in assertions._COMPLETION_CHROME_PATTERNS)}


def completion_id(sub, request):
    ids = completion_candidates(sub)
    request["completion_candidate_ids"] = sorted(ids)
    if len(ids) > 1:
        raise assertions.AssertionError(f"completion ownership ambiguous: {sorted(ids)}")
    if len(ids) != 1:
        raise assertions.AssertionError("one completion ID per request is required")
    assertions.completion_chrome_after_body(sub, body_marker=request["body_marker"], required=True)
    bodies = [row for row in sub.messages if request["body_marker"] in (assertions.relay_body(row) or "")]
    if sum((assertions.relay_body(row) or "").count(request["body_marker"]) for row in bodies) != 1:
        raise assertions.AssertionError("missing or repeated body marker")
    body_ids = [str(row["id"]) for row in bodies]
    if request.get("response_ids", body_ids) != body_ids:
        raise assertions.AssertionError("final body identity changed")
    request.setdefault("response_ids", body_ids)
    return next(iter(ids))

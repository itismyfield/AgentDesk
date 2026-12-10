"""Same-run native input and relay body counts for one exercised channel (#8324 E-68)."""

import re

from . import assertions, source_compare

FIELDS = {"native_user": "native_user_count", "relay_body": "relay_body_count"}


def check(params, *, window, record, context, run_id, expand, evidence_error):
    """Each named marker counts exactly once in its own field; unreadable evidence is an error."""
    if (not isinstance(params, dict) or set(params) != set(FIELDS)
            or any(not isinstance(value, str) or not value.strip() for value in params.values())):
        raise assertions.AssertionError("run_marker_counts requires native_user/relay_body marker text")
    if context is None or record is None:
        raise evidence_error("run_marker_counts requires observation context and result record")
    wanted = {key: expand(value) for key, value in params.items()}
    regex = "|".join(re.escape(marker) for marker in sorted(set(wanted.values())))
    messages = list(window.raw_messages)
    try:
        binding = source_compare.resolve_binding(context.api_base, channel_id=context.channel_id,
                                                 transcript_root=context.transcript_root)
        if binding["provider"] != context.provider:
            raise ValueError("session evidence is not the exercised provider")
        paths = source_compare.run_transcripts(binding, messages, run_id)
        counts = source_compare.compare(paths, messages, marker_regex=regex)
    except (OSError, ValueError, KeyError, TypeError) as error:
        raise evidence_error(f"run marker evidence unreadable: {error}") from error
    observed = {key: (counts.get(marker) or {}).get(FIELDS[key], 0) for key, marker in wanted.items()}
    record["run_marker_counts"] = {"binding": binding, "transcripts": paths, "counts": counts}
    if any(count != 1 for count in observed.values()):
        raise assertions.AssertionError(f"run_marker_counts expected exactly one each, got {observed!r}")

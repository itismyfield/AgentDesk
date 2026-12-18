import re
from pathlib import Path
from typing import Iterator

from .rust_test_sources import production_tokens


def tmux_call(target: str) -> re.Pattern[str]:
    return re.compile(rf"\b(?:platform\s*::\s*)?tmux\s*::\s*(?P<target>{target})\s*\(")


MANAGED_TMUX_KILL_CATEGORY = "managed_tmux_kill_outside_adapter"
MANAGED_TMUX_KILL_PATTERN = tmux_call(r"kill_session(?:_output_timeout|_output|_checked)?")
TMUX_BOUNDARY_PATTERNS = {
    "tmux_bounded_runner_outside_adapter": re.compile(
        r"(?<!fn )\b(?P<target>run_bounded_tmux|run_with_budget)\s*\("
    ),
    "tmux_create_outside_adapter": tmux_call(r"create_session(?:_with_identity)?|respawn_dead_pane"),
    "tmux_input_outside_adapter": tmux_call(
        r"send_keys(?:_timeout)?|send_literal|load_buffer|paste_buffer|set_option"
    ),
    "tmux_observe_outside_adapter": tmux_call(
        r"has_session|session_presence|has_live_pane|pane_liveness(?:_within)?"
        r"|pane_pid|pane_current_path|capture_pane(?:_timeout|_with_escapes)?"
        r"|list_session_names|list_sessions_with_pane_command|list_sessions_with_server_pid"
        r"|is_available|version"
    ),
}
TMUX_COMMAND_VERBS = frozenset({
    "new-session", "new-window", "respawn-pane", "split-window", "send-keys",
    "load-buffer", "paste-buffer", "set-buffer", "set-option", "set-hook",
    "has-session", "list-panes", "capture-pane", "list-sessions", "list-windows",
    "list-clients", "display-message", "attach-session", "detach-client",
    "select-pane", "resize-pane", "rename-session", "set-environment",
    "show-environment", "kill-session", "kill-pane", "kill-server",
})
TMUX_SHELL_COMMAND_PATTERN = re.compile(
    r"\btmux\b[^\n;]*?\b(?P<target>" + "|".join(sorted(TMUX_COMMAND_VERBS)) + r")\b"
)


def is_adapter(rel: str) -> bool:
    roots = ("src/services/session_host/tmux_host", "src/services/platform/tmux")
    return any(rel == root + ".rs" or rel.startswith(root + "/") for root in roots)


def sites(path: Path, source: str, production: str) -> Iterator[tuple[str, int, str]]:
    for category, pattern in (
        (MANAGED_TMUX_KILL_CATEGORY, MANAGED_TMUX_KILL_PATTERN),
        *TMUX_BOUNDARY_PATTERNS.items(),
    ):
        for hit in pattern.finditer(production):
            yield category, hit.start("target"), hit["target"]
    if not any(verb in source for verb in TMUX_COMMAND_VERBS):
        return
    for token in production_tokens(path, raw=source) or []:
        if token.kind != "string":
            continue
        if token.value in TMUX_COMMAND_VERBS:
            yield "tmux_command_args_outside_adapter", source.index('"', token.start) + 1, token.value
        else:
            for hit in TMUX_SHELL_COMMAND_PATTERN.finditer(token.value):
                start = source.index('"', token.start) + 1 + hit.start("target")
                yield "tmux_command_args_outside_adapter", start, hit["target"]

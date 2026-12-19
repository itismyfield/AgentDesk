import math

from . import known_gap, surface_assertions
from .assertion_registry import ASSERTION_OPTIONS


STEP_OPTIONS = {
    "send_prompt": None, "send_discord_prompt": None, "send_keys": None, "send_keys_no_enter": None,
    "wait_for_discord_text": None, "wait_for_raw_discord_text": None, "wait_idle_s": None,
    "deliver_prompt": {"text", "source"}, "restart_dcserver": {"target", "require_status", "allowed_degraded_reasons", "allowed_target_queue_depth"},
    "kill_tui_process": {"timeout_s"}, "observe_provider_exit": {"timeout_s"},
    "kill_pane": {"reverify_session_name_substring"}, "poison_claude_tui_relay_offset": set(),
    "capture_session_identity": {"label"}, "assert_session_preserved": {"label"},
    "capture_provider_session": {"label"},
    "send_prompts_concurrent": {"prompts"}, "fixture_followup_probe": {"prompt"}, "replay_fixture": {"kind", "provider", "frames"},
    "local_control_then_prompt": {"control", "notice", "prompt", "notice_timeout_s", "admission_timeout_s", "quiet_s", "poll_interval_s"},
    "send_timed_response_prompt": {"before_marker", "after_marker", "hold_seconds"}, "send_provider_hold_prompt": {"ok_marker", "marker", "late_marker", "hold_seconds"},
    "wait_for_provider_hold_state": {"ok_marker", "marker", "late_marker", "timeout_s", "poll_interval_s"},
    "cancel_turn": {"force", "timeout_s"}, "delete_status_panel": {"panel_regex"},
    "inject_discord_failure": {"operation", "count"}, "clear_discord_failure": {"operation"},
    "send_keys_sequence": {"keys", "key_interval_s", "interval_s", "mark_prompt_sent", "diagnostic_prompt", "sleep_s"},
    "assert_health": {"timeout_s", "poll_interval_s", "global_active_max", "global_finalizing_max", "forbid_degraded_reasons", "require_status", "allowed_degraded_reasons"},
    "assert_turn_active": {"prompt_sends", "marker_absent"},
}


def validate_scenario_schema(scenario):
    """Reject unexecuted actions/options before the driver can contact a server."""
    for kind, schema in (("steps", STEP_OPTIONS), ("assertions", ASSERTION_OPTIONS)):
        entries = scenario.get(kind, [])
        if not isinstance(entries, list):
            raise ValueError(f"{kind} must be a list")
        for entry in entries:
            if not isinstance(entry, dict):
                raise ValueError(f"{kind} entry must be a mapping: {entry!r}")
            actions = set(entry) & schema.keys()
            if len(actions) != 1:
                raise ValueError(f"{kind} needs exactly one supported action: {entry!r}")
            action = next(iter(actions))
            metadata = {"requires_feature"} if kind == "assertions" else set()
            if action in {"wait_for_discord_text", "wait_for_raw_discord_text"}:
                metadata.add("timeout_s")
            if action == "wait_for_raw_discord_text":
                metadata.add("required")
                if type(entry.get("required", True)) is not bool:
                    raise ValueError("wait_for_raw_discord_text required must be a boolean")
            if action == "wait_for_discord_text":
                metadata.add("relay_author")
            if action in {"send_prompt", "send_discord_prompt", "deliver_prompt", "send_provider_hold_prompt", "send_timed_response_prompt"}:
                metadata.add("post_send_sleep_s")
            if action == "send_discord_prompt" and scenario.get("e36_normal_intake"):
                metadata.update({"request_key", "body_marker", "hold_marker", "relay_author"})
            if "relay_author" in metadata and entry.get("relay_author", "provider") != "provider":
                raise ValueError("relay_author supports only provider")
            if set(entry) - {action} - metadata:
                raise ValueError(f"unsupported {kind} sibling options: {entry!r}")
            value, allowed = entry[action], schema[action]
            if isinstance(value, dict) and (allowed is None or set(value) - allowed):
                raise ValueError(f"unsupported {action} options: {value!r}")
            if kind == "assertions":
                surface_assertions.validate(entry)
            scalar_or_mapping = {"deliver_prompt", "assert_session_preserved", "provider_hold_marker_seen", "raw_text_absent", "marker_absent", "relay_latency_within", "completion_chrome_after_body", "single_status_panel"}
            if allowed is not None and action not in scalar_or_mapping and not isinstance(value, dict):
                raise ValueError(f"{action} requires mapping options")
            if action in {"send_prompt", "send_discord_prompt", "send_keys", "send_keys_no_enter", "wait_for_discord_text", "wait_for_raw_discord_text", "provider_text_present"} and not isinstance(value, str):
                raise ValueError(f"{action} requires text")
            if action in {"no_placeholder_left", "no_duplicate_content", "no_control_chars", "no_resume_prompt_chrome", "no_suppressed_label_chrome", "no_status_chrome"} and value is not True:
                raise ValueError(f"{action} must be true")
            if action == "assert_turn_active":
                sends, marker = value.get("prompt_sends"), value.get("marker_absent")
                if (not isinstance(sends, list) or not sends
                        or any(type(n) is not int or n < 1 for n in sends)
                        or not isinstance(marker, str) or not marker.strip()):
                    raise ValueError("assert_turn_active needs prompt_sends (1-based send numbers) and marker_absent")
            if "post_send_sleep_s" in entry:
                delay = entry["post_send_sleep_s"]
                if type(delay) not in (int, float) or not math.isfinite(delay) or delay < 0:
                    raise ValueError("post_send_sleep_s must be a finite nonnegative number")
            if action == "deliver_prompt":
                text = value.get("text") if isinstance(value, dict) else value
                if not isinstance(text, str) or not text.strip():
                    raise ValueError("deliver_prompt requires nonempty text")
            if action == "deliver_result":
                if "requires_feature" in entry:
                    raise ValueError("deliver_result cannot be feature-gated")
                if not isinstance(value, dict) or not value.get("delivery") or any(not isinstance(v, list) or not v for v in value.values()):
                    raise ValueError("deliver_result requires nonempty delivery allowed values")
    if any("deliver_prompt" in step for step in scenario.get("steps", [])) and not any("deliver_result" in spec for spec in scenario.get("assertions", [])):
        raise ValueError("deliver_prompt requires deliver_result before any POST")
    if scenario.get("id") == "E-8322" or any(
            {"kill_tui_process", "observe_provider_exit", "interrupted_tool_result"} & entry.keys()
            for kind in ("steps", "assertions") for entry in scenario.get(kind, [])):
        actions = [next(iter(STEP_OPTIONS.keys() & entry.keys())) for entry in scenario.get("steps", [])]
        if (scenario.get("id") != "E-8322" or scenario.get("cells") != ["claude-herdr"]
                or scenario.get("explicit_only") is not True or scenario.get("destructive") is not True
                or scenario.get("isolation") != "required" or scenario.get("coverage_class") != "live"
                or scenario.get("agent_mode") != "real_live"
                or actions != ["send_discord_prompt", "kill_tui_process", "observe_provider_exit",
                               "send_discord_prompt", "wait_for_discord_text",
                               "send_discord_prompt", "wait_for_discord_text"]
                or scenario.get("assertions") != [{"interrupted_tool_result": {}}]):
            raise ValueError("E-8322 requires its isolated, explicit Claude Herdr interruption sequence")
        for action, step in zip(actions, scenario["steps"]):
            if action in {"kill_tui_process", "observe_provider_exit", "wait_for_discord_text"}:
                limit = 90 if action == "kill_tui_process" else 120
                options = step if action == "wait_for_discord_text" else step[action]
                timeout = options.get("timeout_s", limit)
                if type(timeout) not in (int, float) or not 0 < timeout <= limit:
                    raise ValueError(f"E-8322 {action} requires a timeout in (0, {limit}]")
    known_gap.validate_known_failing(scenario)

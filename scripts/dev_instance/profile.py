"""Explicit, non-secret feature profiles; no ambient ADK environment copying."""

import json
import re

from .files import AGY_CREDENTIAL_NAMES, InstanceError, LIVE_CREDENTIAL_NAMES

TEST_ANTIGRAVITY_APP_ID = "1573471163663785994"
AGY_ACP_PROFILE = "agy-acp"
# Bot roles, channel count, admitted credentials, pinned app IDs and whether `up` may skip admission.
_AGY_PROFILE = {"providers": ("antigravity",), "channels": 1, "credentials": AGY_CREDENTIAL_NAMES,
                "pinned": {"antigravity": TEST_ANTIGRAVITY_APP_ID}, "gated": False, "verified_run": True}
PROFILES = {
    "tui-live": {"providers": ("claude", "codex"), "channels": 2, "credentials": LIVE_CREDENTIAL_NAMES,
                 "pinned": {}, "gated": True, "verified_run": False},
    "agy-headless": _AGY_PROFILE,
    AGY_ACP_PROFILE: _AGY_PROFILE,
}

ENV_FLAGS = {
    "ADK_BUSY_INJECT": {"off", "external", "all"},
    "ADK_QUEUED_HEAD_INJECT": {"0", "1"},
    "ADK_TURN_PRESENCE_TAIL": {"0", "1"},
    "ADK_INTAKE_ROUTING_MODE": {"disabled", "observe", "enforce"},
    "ADK_IMSG_OBLIGATIONS": {"0"},
}
CHANNEL_FLAGS = {"ADK_BUSY_INJECT_DISCORD_CHANNELS"}
FEATURE_KEYS = {"env", "tui_writer", "tui_turn", "capacity_aware", "preferred_node"}


class Unevaluable(InstanceError):
    """The requested behavior cannot be evaluated without its preconditions."""


def exact_keys(value, keys):
    if not isinstance(value, dict) or set(value) != set(keys):
        raise InstanceError("invalid declaration fields")


def same_json(left, right):
    return json.dumps(left, sort_keys=True, allow_nan=False) == json.dumps(right, sort_keys=True, allow_nan=False)


def snowflake(value):
    if not isinstance(value, str) or not re.fullmatch(r"[1-9][0-9]{0,19}", value):
        raise InstanceError("test IDs must be positive u64 strings")
    if int(value) > 2**64 - 1:
        raise InstanceError("test ID exceeds u64")
    return value


def profile_spec(profile):
    spec = PROFILES.get(profile.get("name")) if isinstance(profile, dict) and isinstance(profile.get("name"), str) else None
    if spec is None:
        raise InstanceError("unsupported profile")
    return spec


def spec_for_bots(bots):
    """Select the identity contract for these roles, shared by both agy profiles."""
    for spec in PROFILES.values():
        if isinstance(bots, dict) and set(bots) == {*spec["providers"], "driver"}:
            return spec
    raise InstanceError("declared bot roles match no profile")


def home_cycle(profile):
    features = profile.get("features", {})
    return (profile.get("name") == AGY_ACP_PROFILE and features.get("capacity_aware") is True
            and features.get("preferred_node") == "test-home")


def home_move(manifest, run):
    phase = run.get("home_phase") if run else None
    if home_cycle(manifest["profile"]) and type(phase) is int and phase in (0, 1):
        return {"root": manifest["root"], "nonce": run["nonce"], "pid": run["pid"],
                "action": ("agy-standby", "agy-home")[phase]}
    return None


def validate_profile(profile):
    if isinstance(profile, dict) and set(profile) == {"schema_version", "name", "bots", "channels"}:
        raise Unevaluable("missing feature declarations")
    human = isinstance(profile, dict) and profile.get("name") in (AGY_ACP_PROFILE, "tui-live") and "human_user" in profile
    exact_keys(profile, {"schema_version", "name", "bots", "channels", "features", *(("human_user",) if human else ())})
    spec = profile_spec(profile)
    if type(profile["schema_version"]) is not int or profile["schema_version"] != 1:
        raise InstanceError("unsupported profile")
    exact_keys(profile["bots"], {*spec["providers"], "driver"})
    bot_ids = [snowflake(value) for value in profile["bots"].values()]
    if any(profile["bots"][role] != value for role, value in spec["pinned"].items()):
        raise InstanceError("profile bot differs from its pinned test application")
    channels = profile["channels"]
    if not isinstance(channels, list) or len(channels) != spec["channels"]:
        raise InstanceError("profile test channel count differs")
    channels = [snowflake(value) for value in channels]
    if human:
        bot_ids.append(snowflake(profile["human_user"]))
    if len(set(bot_ids + channels)) != len(bot_ids) + len(channels):
        raise InstanceError("test IDs must be distinct")
    features = profile["features"]
    if not isinstance(features, dict) or set(features) - FEATURE_KEYS - {"routines", "herdr_claude", "herdr_codex"}:
        raise InstanceError("invalid feature fields")
    if FEATURE_KEYS - set(features):
        raise Unevaluable("missing feature declarations")
    flags = features["env"]
    if not isinstance(flags, dict) or set(flags) - (ENV_FLAGS.keys() | CHANNEL_FLAGS):
        raise InstanceError("feature environment key is not allowed")
    if set(flags) != ENV_FLAGS.keys() | CHANNEL_FLAGS:
        raise Unevaluable("missing feature flags")
    applied = {}
    for key, allowed in ENV_FLAGS.items():
        if not isinstance(flags[key], str) or flags[key] not in allowed:
            raise InstanceError("invalid feature flag value")
        applied[key] = flags[key]
    for key in sorted(CHANNEL_FLAGS):
        selected = flags[key]
        if not isinstance(selected, list) or len(set(map(str, selected))) != len(selected):
            raise InstanceError("invalid feature channel selection")
        if any(snowflake(value) not in channels for value in selected):
            raise InstanceError("feature channel outside test allowlist")
        applied[key] = ",".join(selected)
    for key in ("tui_writer", "tui_turn", "capacity_aware"):
        if type(features[key]) is not bool:
            raise InstanceError("feature switches must be explicit booleans")
    if "routines" in features and type(features["routines"]) is not bool:
        raise InstanceError("feature switches must be explicit booleans")
    for key in ("herdr_claude", "herdr_codex"):
        if key in features and (
                profile["name"] != "tui-live" or type(features[key]) is not bool
                or (features[key] and not (features["tui_writer"] and features["tui_turn"]))):
            raise InstanceError(f"{key} requires a boolean in tui-live and both TUI writer and turn when enabled")
    if profile["name"] == AGY_ACP_PROFILE and not features["tui_writer"]:
        raise InstanceError("agy-acp requires its test channel in the writer list")
    if features["preferred_node"] != "local" and not home_cycle(profile):
        raise InstanceError("invalid test node preference")
    return applied


def require_preconditions(manifest, witness):
    """Require observed flags, host and local node before evaluating a scenario."""
    if not isinstance(witness, dict):
        raise Unevaluable("missing precondition witness")
    expected = {
        "instance_id": manifest["instance_id"],
        "head": manifest["head"],
        "applied_env": manifest["applied_env"],
        "features": manifest["profile"]["features"],
        "host": "local",
        "execution_node": manifest["execution_node_id"],
    }
    if not same_json(witness, expected):
        raise Unevaluable("precondition witness mismatch")
    features = manifest["profile"]["features"]
    if not profile_spec(manifest["profile"])["gated"]:
        return
    if (not all(features[key] for key in ("tui_writer", "tui_turn", "capacity_aware"))
            or manifest["applied_env"]["ADK_BUSY_INJECT"] == "off"
            or manifest["applied_env"]["ADK_INTAKE_ROUTING_MODE"] != "enforce"
            or manifest["applied_env"]["ADK_QUEUED_HEAD_INJECT"] != "1"
            or manifest["applied_env"]["ADK_TURN_PRESENCE_TAIL"] != "1"
            or set(manifest["applied_env"]["ADK_BUSY_INJECT_DISCORD_CHANNELS"].split(","))
            != set(manifest["profile"]["channels"])):
        raise Unevaluable("required feature gate is off")

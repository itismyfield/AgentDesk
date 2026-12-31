"""Explicit, non-secret feature profiles; no ambient ADK environment copying."""

import json
import re

from .files import InstanceError

PROFILE_NAME = "tui-live"
PROFILE_NAMES = (PROFILE_NAME, "tui-live-2")
PROVIDERS = ("claude", "codex")

ENV_FLAGS = {
    "ADK_TURN_PRESENCE_TAIL": {"0", "1"},
    "ADK_INTAKE_ROUTING_MODE": {"disabled", "observe", "enforce"},
}
CHANNEL_FLAG = "ADK_BUSY_INJECT_DISCORD_CHANNELS"
FEATURE_KEYS = {"env", "tui_writer", "tui_turn", "preferred_node"}
RUN_FEATURE_KEYS = {"routines", "claude_agent", "codex_agent", "peer_agents", "project_goals", "move_phase", "config_hot_reload"}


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


def resolve_profile(profile, features):
    if not isinstance(profile, dict) or not isinstance(features, dict):
        raise InstanceError("invalid declaration fields")
    options = profile.get("features")
    if isinstance(options, dict):
        features.update({key: options[key] for key in RUN_FEATURE_KEYS & options.keys()})
    flags = features.get("env")
    if isinstance(flags, dict) and CHANNEL_FLAG in flags:
        if flags[CHANNEL_FLAG] != "all":
            raise InstanceError("invalid feature channel selection")
        flags[CHANNEL_FLAG] = profile.get("channels")
    return {**profile, "features": features}


def channel_agent(profile, provider):
    return "claude" if profile["features"].get("project_goals") else provider


def validate_profile(profile):
    required = {"schema_version", "name", "bots", "channels", "category_id"}
    human = isinstance(profile, dict) and "human_user" in profile
    exact_keys(profile, required | ({"features", "human_user"} if human else {"features"}))
    if type(profile["schema_version"]) is not int or profile["schema_version"] != 1 or profile["name"] not in PROFILE_NAMES:
        raise InstanceError("unsupported profile")
    exact_keys(profile["bots"], {*PROVIDERS, "driver"})
    bot_ids = [snowflake(value) for value in profile["bots"].values()]
    channels = profile["channels"]
    if not isinstance(channels, list) or len(channels) != len(PROVIDERS):
        raise InstanceError("profile test channel count differs")
    channels = [snowflake(value) for value in channels]
    if human:
        bot_ids.append(snowflake(profile["human_user"]))
    ids = bot_ids + channels + [snowflake(profile["category_id"])]
    if len(set(ids)) != len(ids):
        raise InstanceError("test IDs must be distinct")
    features = profile["features"]
    if not isinstance(features, dict) or set(features) - FEATURE_KEYS - RUN_FEATURE_KEYS:
        raise InstanceError("invalid feature fields")
    if FEATURE_KEYS - set(features):
        raise Unevaluable("missing feature declarations")
    if "move_phase" in features and features["move_phase"] not in ("write", "return"):
        raise InstanceError("invalid move phase")
    agent = features.get("claude_agent", {})
    if (not isinstance(agent, dict) or agent.keys() - {"kind", "model", "role_file", "ask_permission"}
            or type(agent.get("ask_permission", False)) is not bool
            or agent.get("kind", "general") not in ("general", "secretary")
            or agent.get("model", "haiku") not in ("haiku", "sonnet")):
        raise InstanceError("invalid Claude test agent declaration")
    if "role_file" in agent and (not isinstance(agent["role_file"], str) or not re.fullmatch(
            r"tests/fixtures/dev_instance_roles/[a-z][a-z0-9_-]{0,63}\.md", agent["role_file"])):
        raise InstanceError("role file must be a named dev-instance test fixture")
    codex = features.get("codex_agent", {})
    if (not isinstance(codex, dict) or codex.keys() - {"ask_permission"}
            or type(codex.get("ask_permission", False)) is not bool):
        raise InstanceError("invalid Codex test agent declaration")
    flags = features["env"]
    if not isinstance(flags, dict) or set(flags) - (ENV_FLAGS.keys() | {CHANNEL_FLAG}):
        raise InstanceError("feature environment key is not allowed")
    if set(flags) != ENV_FLAGS.keys() | {CHANNEL_FLAG}:
        raise Unevaluable("missing feature flags")
    applied = {}
    for key, allowed in ENV_FLAGS.items():
        if not isinstance(flags[key], str) or flags[key] not in allowed:
            raise InstanceError("invalid feature flag value")
        applied[key] = flags[key]
    selected = flags[CHANNEL_FLAG]
    if not isinstance(selected, list) or len(set(map(str, selected))) != len(selected):
        raise InstanceError("invalid feature channel selection")
    if any(snowflake(value) not in channels for value in selected):
        raise InstanceError("feature channel outside test allowlist")
    applied[CHANNEL_FLAG] = ",".join(selected)
    for key in ("tui_writer", "tui_turn", "routines", "peer_agents", "project_goals", "config_hot_reload"):
        if key in features and type(features[key]) is not bool:
            raise InstanceError("feature switches must be explicit booleans")
    if features.get("project_goals") and features.get("peer_agents"):
        raise InstanceError("project goals do not support peer agents")
    if features["preferred_node"] != "local":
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
    if (not all(features[key] for key in ("tui_writer", "tui_turn"))
            or manifest["applied_env"]["ADK_INTAKE_ROUTING_MODE"] != "enforce"
            or manifest["applied_env"]["ADK_TURN_PRESENCE_TAIL"] != "1"
            or set(manifest["applied_env"][CHANNEL_FLAG].split(","))
            != set(manifest["profile"]["channels"])):
        raise Unevaluable("required feature gate is off")

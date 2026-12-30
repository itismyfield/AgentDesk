from pathlib import Path

from .files import InstanceError, read_regular_text

GOAL_REVIEWS = {"goal-restart-once", "goal-second-opinion", "goal-short-more"}


def select_review(profile_path, profile):
    if profile_path.name != "tui-live.json" or not isinstance(profile, dict):
        return set()
    options = profile.get("features", {})
    if not isinstance(options, dict):
        return set()
    try:
        plan = read_regular_text(profile_path.with_name("preland.files"))
    except FileNotFoundError:
        return set()
    fields = plan.split("\0")
    if fields.pop() or len(fields) % 2:
        raise InstanceError("invalid preland scenario list")
    selected = set()
    for cell, script in zip(fields[::2], fields[1::2]):
        key, _, scenario = cell.partition(":")
        if key and scenario and Path(script).parts[-3:] == (key, "preland", scenario):
            selected.add(scenario)
    if "project_goals" not in options and selected & GOAL_REVIEWS:
        profile["features"] = {**options, "project_goals": True}
    return selected

from pathlib import Path

from .files import InstanceError, read_regular_text

GOAL_REVIEWS = {"goal-restart-once", "goal-second-opinion", "goal-short-more"}


def select_review(profile_path, profile):
    if profile_path.name != "tui-live.json" or not isinstance(profile, dict):
        return
    options = profile.get("features", {})
    if not isinstance(options, dict) or "project_goals" in options:
        return
    try:
        plan = read_regular_text(profile_path.with_name("preland.files"))
    except FileNotFoundError:
        return
    fields = plan.split("\0")
    if fields.pop() or len(fields) % 2:
        raise InstanceError("invalid preland scenario list")
    for cell, script in zip(fields[::2], fields[1::2]):
        key, _, scenario = cell.partition(":")
        if key and scenario in GOAL_REVIEWS and Path(script).parts[-3:] == (key, "preland", scenario):
            profile["features"] = {**options, "project_goals": True}
            return

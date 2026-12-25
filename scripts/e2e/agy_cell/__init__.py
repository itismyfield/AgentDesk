"""agy headless E2E cell that runs only inside an agy-headless test instance."""

NOT_LIVE_BEFORE_DEADLINE = "not_live_before_deadline"
_UP_EXITED = "up_exited:"


def up_exit_reason(status, reason):
    label = f"{_UP_EXITED}{status or 'UNKNOWN'}"
    return f"{label}:{reason}" if reason else label


def is_startup_reason(reason):
    return isinstance(reason, str) and (reason == NOT_LIVE_BEFORE_DEADLINE or reason.startswith(_UP_EXITED))

import re
import sys
import tomllib

from nextest_removal import PlanError


DEFAULT_FILTER_LINE = 'default-filter = "all()"'


def _filter_ids(expr, ids):
    tokens = re.findall(r"(binary_id|test)\(=([\w:.-]+)\)|test\(/([\w:()|^$.-]+)/\)|(not\b|\S)", expr)[::-1]
    precedence = {"|": 1, "&": 2}

    def parse(level=1):
        field, exact, regex, op = tokens.pop()
        if field:
            index = 0 if field == "binary_id" else 1
            selected = {t for t in ids if t[index] == exact}
        elif regex:
            search = re.compile(regex).search
            selected = {t for t in ids if search(t[1])}
        elif op == "not":
            selected = ids - parse(3)
        elif op == "(":
            selected = parse()
            if tokens.pop()[-1] != ")":
                raise ValueError
        else:
            raise ValueError
        while tokens and (priority := precedence.get(tokens[-1][-1], 0)) >= level:
            operator = tokens.pop()[-1]
            right = parse(priority + 1)
            selected = selected & right if operator == "&" else selected | right
        return selected

    matches = parse()
    if tokens:
        raise ValueError
    return matches


def _serial_groups(cfg, universe):
    """Test IDs of each max-threads = 1 group, in override order; every group runs as its own serial line."""
    pending, serial = set(universe), {}
    for index, override in enumerate(cfg["profile"]["ci"].get("overrides", []), 1):
        if "test-group" not in override:
            continue
        try:
            if "platform" in override:
                raise ValueError
            matches = _filter_ids(override["filter"], pending)
        except (IndexError, KeyError, TypeError, ValueError, re.error, RecursionError):
            print(f"::warning::unsupported nextest group filter in CI override {index}; "
                  f"treating {len(pending)} remaining tests as serial", file=sys.stderr)
            serial.setdefault(override["test-group"], set()).update(pending)
            break
        if cfg.get("test-groups", {}).get(override["test-group"], {}).get("max-threads") == 1:
            serial.setdefault(override["test-group"], set()).update(matches)
        pending -= matches
    return tuple(serial.values())


def _check_base_config(cfg):
    ci = cfg.get("profile", {}).get("ci", {})
    expected = {"default-filter": "all()", "retries": 0, "flaky-result": "fail",
                "fail-fast": False, "test-threads": 4}
    for key, value in expected.items():
        if type(ci.get(key)) is not type(value) or ci.get(key) != value:
            raise PlanError(f"base config profile.ci.{key} must be {value!r}, got {ci.get(key)!r}")
    if cfg.get("profile", {}).get("default", {}).get("retries", 0) != 0:
        raise PlanError("base config profile.default.retries must be 0")
    for name, profile in cfg.get("profile", {}).items():
        for override in profile.get("overrides", []):
            if "retries" in override or "flaky-result" in override:
                raise PlanError(f"base config profile.{name} overrides may not set retries; "
                                "use the retry policy file")
    return ci["test-threads"]


def base_config(base_text, universe):
    cfg = tomllib.loads(base_text)
    test_threads = _check_base_config(cfg)
    lines = base_text.splitlines()
    hits = [i for i, line in enumerate(lines) if line.strip() == DEFAULT_FILTER_LINE]
    if len(hits) != 1:
        raise PlanError(f"base config must contain exactly one `{DEFAULT_FILTER_LINE}` line")
    return (tuple(lines), hits[0]), _serial_groups(cfg, universe), test_threads

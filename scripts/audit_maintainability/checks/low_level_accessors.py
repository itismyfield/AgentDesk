"""Per-site no-growth audit for raw host-policy access outside its owners."""
from __future__ import annotations

from collections import Counter
from hashlib import sha256
from io import BytesIO
import json
from pathlib import Path
import subprocess
import tarfile
from tempfile import TemporaryDirectory

from ratchet_admission import _git_text, comparison_base

from ..rust_accessor_scan import (Token, boot_bindings, call_arguments, exports_for,
                                imports, pairs, production_walk, receiver_start, resolve,
                                scopes, tokens)
from .. import common
from ..common import Finding
from . import CheckSpec

CONFIG = ("src/config/session_hosts.rs", "src/config/session_hosts/")
INVENTORY = (*CONFIG, "src/services/session_host/herdr_registry.rs",
             "src/services/session_host/herdr/managed_config/maintenance.rs",
             "src/services/session_host/herdr/policy/diagnostics.rs")
RULES = {
    "herdr_endpoint": {"accessor": "herdr_endpoint", "owned_paths": INVENTORY},
    "herdr_configured_for_tui_launch": {"accessor": "herdr_configured_for_tui_launch",
        "owned_paths": ("src/services/herdr_launch.rs", "src/services/herdr_launch/")},
    "configured_channel_ids": {"accessor": "configured_channel_ids", "owned_paths": CONFIG},
    "with_boot": {"accessor": "with_boot", "owned_paths": INVENTORY},
    "boot_channels": {"accessor": "channels", "owned_paths": INVENTORY},
}


PG_SYMBOLS = ("run_async_bridge_pg", "block_on_pg_result", "block_on_pg_result_before")
PG_OWNER = "src/utils/async_bridge.rs"
PG_BASELINE = Path("scripts/audit_maintainability/baselines/pg_bridge_calls.json")


def owned(path, paths):
    return any(path.startswith(p) if p.endswith("/") else path == p for p in paths)


def identity(row):
    return tuple(row[k] for k in ("rule", "path", "enclosing_fn", "normalized_hash"))


def compare(accepted, candidate, *, relabel=False):
    """Deletions buy no new sites; relabeling preserves the complete hash multiset."""
    metadata = {}
    for row in [*accepted, *candidate]:
        config = (row["accessor"], tuple(row["owned_paths"]))
        if row["rule"] in metadata and metadata[row["rule"]] != config:
            return ["accessor or owner scope changed"]
        metadata[row["rule"]] = config
    key = (lambda r: (r["rule"], r["normalized_hash"])) if relabel else identity
    def counts(rows):
        result = Counter()
        for row in rows:
            if type(row["count"]) is not int or row["count"] < 1:
                raise ValueError("site count must be a positive integer")
            result[key(row)] += row["count"]
        return result
    old, new = counts(accepted), counts(candidate)
    if relabel:
        return [] if old == new else ["relabel requires identical (rule, normalized hash) multiplicities"]
    return [f"new/increased accessor site {site}: {new[site]} > {old[site]}" for site in sorted(new) if new[site] > old[site]]


def _sites(path, text, production, *, module=(), exports=None):
    ts = tokens(text)
    matched = pairs(ts)
    metadata, declarations = scopes(ts, matched)
    aliases, excluded = imports(ts, production, metadata)
    values, rows = [t.value for t in ts], {}
    bindings = boot_bindings(ts, metadata, aliases, matched, module=module, exports=exports)
    for i, token in enumerate(ts):
        if (i in excluded or i in declarations or token.kind != "code" or token.start not in production
                or not (token.value[0].isalpha() or token.value[0] == "_")):
            continue
        start, names = i, [token.value]
        while start >= 2 and values[start - 1] == "::":
            start -= 2
            names.insert(0, values[start])
        if values[i + 1:i + 2] == ["::"] and values[i + 2:i + 3] != ["<"]:
            continue
        scope, function = metadata[i]
        names = resolve(names, scope, aliases, module=module, exports=exports)
        accessor = names[-1]
        rule = accessor if accessor in RULES and accessor != "boot_channels" else None
        if rule is None and accessor != "channels":
            continue
        method = values[max(0, start - 1):start] == ["."]
        if accessor == "channels" and names[-2:-1] == ["BootSessionHosts"]:
            rule = "boot_channels"
        receiver = receiver_start(values, start, matched) if method else start
        if accessor == "channels" and method:
            kinds = [kind for name, kind, fn, where, lo, hi in bindings
                     if name == values[receiver] and (fn == function or fn == "<module>")
                     and scope[:len(where)] == where and lo <= i <= hi]
            if kinds[-1:] == ["BootSessionHosts"]:
                rule = "boot_channels"
        if rule is None or owned(path, RULES[rule]["owned_paths"]):
            continue
        # A reference passed as a function value is a site too; imports/definitions are not.
        opening = call_arguments(values, i)
        end = matched[opening] + 1 if opening is not None else i + 1
        normalized = [("accessor", rule)]
        if method:
            normalized.extend((t.kind, t.value) for t in ts[receiver:start])
        normalized.extend((t.kind, t.value) for t in ts[i + 1:end])
        digest = sha256(json.dumps(normalized, separators=(",", ":")).encode()).hexdigest()
        row = {"rule": rule, "accessor": RULES[rule]["accessor"], "owned_paths": list(RULES[rule]["owned_paths"]),
               "path": path, "enclosing_fn": function, "normalized_hash": digest, "count": 1, "line": token.line}
        key = identity(row)
        if key in rows:
            rows[key]["count"] += 1
        else:
            rows[key] = row
    return list(rows.values())


def _syntax(source):
    ts = []
    for token in source:
        if (token.value == ":" and token.kind == "punct" and ts
                and ts[-1].value == ":" and ts[-1].kind == "code"
                and ts[-1].start + 1 == token.start):
            prior = ts[-1]
            ts[-1] = Token("::", prior.start, prior.line)
        else:
            ts.append(Token(token.value, token.start, token.line,
                            "literal" if token.kind == "string" else "code"))
    return ts


def _bridge_sites(ts, metadata, declared, aliases, excluded, module, exports):
    values = [t.value for t in ts]
    local = {}
    for index in declared:
        local.setdefault(values[index], set()).add(metadata[index][0])
    for i, token in enumerate(ts):
        if token.kind != "code" or i in excluded or i in declared or not token.value.isidentifier():
            continue
        if call_arguments(values, i) is None:
            continue
        start = i
        while start >= 2 and values[start - 1] == "::":
            start -= 2
        if start and values[start - 1] == ".":
            continue
        scope, _ = metadata[i]
        if start == i and any(scope[:len(where)] == where for where in local.get(token.value, ())):
            continue
        names = resolve(values[start:i + 1:2], scope, aliases, module=module, exports=exports)
        if names[:1] == ["adk_runtime"]:
            names = names[1:]
        if names[:-1] == ["utils", "async_bridge"] and names[-1] in PG_SYMBOLS:
            yield names[-1], token.line


def _scan(repo, *, accessors=True, bridges=True):
    repo = repo.resolve()
    scanned = production_walk(repo)
    if not scanned.roots:
        raise ValueError("no Rust crate roots found")
    for failures in scanned.failures:
        if failures:
            raise ValueError("; ".join(failures))
    if scanned.error is not None:
        raise scanned.error
    sources = {}
    inventory = scanned.inventory
    if bridges:
        unresolved = [problem for problem in inventory.unreadable
                      if " uncertain test-only range:" not in problem]
        if unresolved:
            raise ValueError("; ".join(unresolved))
    for path, ts in inventory.source_tokens.items():
        if ts is not None:
            sources.setdefault(path, set()).update(t.start for t in ts if t.kind != "string")
    exports, views = {}, {}
    for path, production in sorted(sources.items()):
        ts = _syntax(inventory.source_tokens[path])
        metadata, _ = scopes(ts, pairs(ts))
        aliases, excluded = imports(ts, production, metadata)
        module = min(inventory.modules[path])
        exports.update(exports_for(ts, metadata, aliases, module))
        views[path] = (ts, aliases, excluded, module)
    names = {config["accessor"] for config in RULES.values()}
    bridge_names = set(PG_SYMBOLS)
    bridge_exports = {key: target for key, target in exports.items()
                      if key not in inventory.logical_modules}
    for key, target in exports.items():
        if resolve(target, (), {}, exports=exports)[-1] in names:
            names.add(key[-1])
    for key, target in bridge_exports.items():
        if resolve(target, (), {}, exports=bridge_exports)[-1] in PG_SYMBOLS:
            bridge_names.add(key[-1])
    rows, calls = [], []
    for path, production in sorted(sources.items()):
        ts, aliases, excluded, module = views[path]
        present = {t.value for t in ts if t.kind == "code"}
        relative = path.relative_to(repo).as_posix()
        if accessors and present & names:
            rows.extend(_sites(relative, inventory.source_texts[path], production,
                               module=module, exports=exports))
        if bridges and relative != PG_OWNER and present & bridge_names:
            metadata, declared = scopes(ts, pairs(ts))
            calls.extend((relative, symbol, line) for symbol, line in
                         _bridge_sites(ts, metadata, declared, aliases, excluded, module, bridge_exports))
    return sorted(rows, key=identity), calls


def scan(repo):
    return _scan(repo, bridges=False)[0]


def _counts(calls):
    counts = Counter(symbol for _, symbol, _ in calls)
    return {symbol: counts[symbol] for symbol in PG_SYMBOLS}


def _baseline(text):
    def unique(items):
        if len(dict(items)) != len(items):
            raise ValueError("duplicate PG bridge baseline key")
        return dict(items)
    value = json.loads(text, object_pairs_hook=unique)
    if (not isinstance(value, dict) or set(value) != {"schema_version", "counts"}
            or type(value["schema_version"]) is not int or value["schema_version"] != 1
            or not isinstance(value["counts"], dict) or set(value["counts"]) != set(PG_SYMBOLS)
            or any(type(n) is not int or n < 0 for n in value["counts"].values())):
        raise ValueError("invalid PG bridge baseline")
    return value["counts"]


def _base_calls(repo, base):
    def git(*args):
        return subprocess.check_output(["git", "-C", str(repo), *args], stderr=subprocess.PIPE)
    paths = git("ls-tree", "--name-only", base, "--", "src", "crates", "Cargo.toml").decode().splitlines()
    with TemporaryDirectory() as directory:
        with tarfile.open(fileobj=BytesIO(git("archive", base, "--", *paths))) as archive:
            archive.extractall(directory, filter="data")
        return _scan(Path(directory), accessors=False)[1]


def _bridge_growth(repo, calls):
    accepted = _baseline((repo / PG_BASELINE).read_text("utf-8"))
    measured = _counts(calls)
    if accepted != measured:
        yield f"PG bridge baseline differs: actual={measured}, baseline={accepted}"
    if not (repo / ".git").exists():
        return
    base, error = comparison_base(repo)
    if error or base is None:
        raise ValueError(error or "missing PG bridge comparison base")
    prior, present = _git_text(repo, base, PG_BASELINE.as_posix())
    old = _baseline(prior) if present else _counts(_base_calls(repo, base))
    if sum(measured.values()) > sum(old.values()):
        yield f"PG bridge calls grew against {base}: {sum(old.values())} -> {sum(measured.values())}"
    if sum(accepted.values()) > sum(old.values()):
        yield f"PG bridge baseline grew against {base}: {sum(old.values())} -> {sum(accepted.values())}"


def _run(_allowlist):
    from .low_level_accessor_baseline import DIRECTORY, baseline_growth, load_baselines
    repo = common.REPO_ROOT
    accepted = None
    try:
        accepted = load_baselines(repo)
    except FileNotFoundError as exc:
        yield Finding("low_level_accessors", "warn", str(DIRECTORY), None,
                      "accessor baseline missing; skipping accessor ratchet",
                      {"missing_path": str(exc.filename)})
    except (OSError, ValueError, KeyError, TypeError) as exc:
        yield Finding("low_level_accessors", "error", str(DIRECTORY), None, str(exc))
    try:
        rows, calls = _scan(repo, accessors=accepted is not None)
    except (OSError, ValueError, KeyError, TypeError) as exc:
        yield Finding("pg_bridge_calls", "error", str(PG_BASELINE), None, str(exc))
        if accepted is not None:
            yield Finding("low_level_accessors", "error", str(DIRECTORY), None, str(exc))
        return
    if accepted is not None:
        for error in compare(accepted, rows) + baseline_growth(repo, accepted):
            yield Finding("low_level_accessors", "error", str(DIRECTORY), None, error)
        for row in rows:
            yield Finding("low_level_accessors", "info", row["path"], row["line"],
                          f"{row['rule']} in {row['enclosing_fn']} (count={row['count']})", row)
    try:
        for error in _bridge_growth(repo, calls):
            yield Finding("pg_bridge_calls", "error", str(PG_BASELINE), None, error)
    except (subprocess.CalledProcessError, tarfile.TarError, OSError, ValueError, KeyError, TypeError) as exc:
        yield Finding("pg_bridge_calls", "error", str(PG_BASELINE), None, str(exc))
    for path, symbol, line in calls:
        yield Finding("pg_bridge_calls", "info", path, line, symbol, {"symbol": symbol})
    counts = _counts(calls)
    yield Finding("pg_bridge_calls", "info", str(PG_BASELINE), None,
                  f"PG bridge calls: {sum(counts.values())}", counts)


CHECK = CheckSpec(key="low_level_accessors", title="Low-level host accessors", hard_gate=True,
                  description="Raw accessor site multiset outside policy owners may only shrink.", runner=_run)

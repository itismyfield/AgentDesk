import argparse
from collections import Counter
from itertools import pairwise
import json
from pathlib import Path
import re
import sys

if __package__:
    sys.path.insert(0, str(Path(__file__).resolve().parent))
from audit_maintainability.rust_accessor_scan import (
    call_arguments, exports_for, imports, inert_tokens, pairs, production_inventory, resolve, scopes, tokens,
)
from rust_lex import literal_content, type_arguments_end

CALLS = {"query", "query_as", "query_scalar", "query_with", "query_as_with", "query_scalar_with", "raw_sql"}
KINDS = ("literal", "nonliteral", "unsupported_kind", "error")
PREPARABLE = set("SELECT VALUES TABLE WITH INSERT UPDATE DELETE MERGE".split())
UTILITY = set("""ABORT ALTER ANALYZE ANALYSE BEGIN CALL CHECKPOINT CLOSE CLUSTER COMMENT COMMIT COPY
    CREATE DEALLOCATE DECLARE DISCARD DO DROP END EXECUTE EXPLAIN FETCH GRANT IMPORT LISTEN LOAD LOCK
    MOVE NOTIFY PREPARE REASSIGN REFRESH REINDEX RELEASE RESET REVOKE ROLLBACK SAVEPOINT SECURITY SET
    SHOW START TRUNCATE UNLISTEN VACUUM""".split())
SQL_PART = re.compile(
    r"[ \t\f\v\n\r]+|--[^\n\r]*|/\*|\$(?:[A-Za-z_\x80-\U0010ffff][\w\x80-\U0010ffff]*)?\$|"
    r"[Ee]'|[A-Za-z_\x80-\U0010ffff][\w$\x80-\U0010ffff]*|.", re.S)
QUOTED = {"'": re.compile(r"(?:[^']|'')*'"), '"': re.compile(r'(?:""|[^"])*"'),
          "E'": re.compile(r"(?:\\.|''|[^'\\])*'", re.S)}
COMMENT = re.compile(r"/\*|\*/")


def _sql_parts(sql):
    if "\0" in sql:
        raise ValueError("NUL in SQL")
    i = 0
    while i < len(sql):
        match = SQL_PART.match(sql, i)
        part, i = match[0], match.end()
        if part.isspace() or part.startswith("--"):
            continue
        if part == "/*":
            depth = 1
            while depth:
                edge = COMMENT.search(sql, i)
                if not edge:
                    raise ValueError("unterminated SQL comment")
                depth += 1 if edge[0] == "/*" else -1
                i = edge.end()
            continue
        if part.upper() in QUOTED:
            end = QUOTED[part.upper()].match(sql, i)
            if not end:
                raise ValueError("unterminated SQL quote")
            i = end.end()
        elif len(part) > 1 and part.startswith("$"):
            end = sql.find(part, i)
            if end < 0:
                raise ValueError("unterminated SQL dollar quote")
            i = end + len(part)
        yield part


def classify_sql(sql):
    head, depth, ended, batch = None, 0, False, False
    for part in _sql_parts(sql):
        batch |= ended
        depth += (part == "(") - (part == ")")
        if depth < 0 or part == ";" and depth:
            raise ValueError("uncertain SQL statement boundary")
        if part == ";":
            ended = True
        elif not head and part != "(":
            head = part.upper()
    if not head or depth:
        raise ValueError("empty or unterminated SQL statement")
    if batch:
        return dict(kind="unsupported_kind", reason="SQL batch")
    if head in UTILITY:
        return dict(kind="unsupported_kind", reason=f"utility: {head}")
    if head not in PREPARABLE:
        raise ValueError("unknown SQL statement kind")
    return dict(kind="literal", sql=sql)


def _argument(ts, values, opening, matched, call):
    start, end = opening + 1, matched[opening]
    i, edges = start, [opening]
    while i < end:
        if i in matched:
            i = matched[i] + 1
        elif values[i:i + 2] == ["::", "<"]:
            i = type_arguments_end(values, i + 1)
        else:
            if values[i] == ",":
                edges.append(i)
            i += 1
    if edges[-1] != end - 1:
        edges.append(end)
    if len(edges) != 2 + call.endswith("_with") or any(a + 1 >= b for a, b in pairwise(edges)):
        raise ValueError("missing or unexpected SQLx argument")
    end = edges[1]
    while values[start] == "(" and matched[start] == end - 1:
        start, end = start + 1, end - 1
    if start == end:
        raise ValueError("empty SQLx argument")
    arg = ts[start]
    if arg.kind == "literal":
        if start + 1 == end:
            return classify_sql(literal_content(arg.value, strict=True))
        if ts[start + 1].kind == "literal":
            raise ValueError("adjacent Rust literals")
    j = start + 1
    while j + 1 < end and values[j] == "::" and values[j + 1].isidentifier():
        j += 2
    if values[j] == "!":
        j += 1
    arg_name = "".join(values[start:j]) if arg.value.isidentifier() else "<expression>"
    return dict(kind="nonliteral", reason="first argument is not a direct literal", argument=arg_name)


def sql_calls(path, view, module, exports):
    ts, matched, metadata, excluded, aliases, production = view
    values = [t.value for t in ts]
    excluded = excluded | inert_tokens(values, matched)
    for i, token in enumerate(ts[:-1]):
        if (i in excluded or token.start not in production or not token.value.isidentifier()
                or values[i + 1] != "(" and values[i + 1:i + 3] != ["::", "<"]):
            continue
        start = i
        while (start >= 2 and values[start - 1] == "::" and values[start - 2].isidentifier()
               and values[start - 2] not in {"return", "yield", "break", "if", "match", "in", "while"}):
            start -= 2
        if start and values[start - 1] == ".":
            continue
        scope, function = metadata[i]
        names = values[start:i + 1:2]
        if not start or values[start - 1] != "::":
            names = resolve(names, scope, aliases, module=module, exports=exports)
            if names[0] != "sqlx" and (names[0],) in exports:
                names = resolve(names, (), {}, exports=exports)
        if len(names) != 2 or names[0] != "sqlx" or names[1] not in CALLS:
            continue
        site = dict(path=path, offset=token.start, line=token.line, function=function, call=f"sqlx::{names[1]}")
        try:
            opening = call_arguments(values, i)
            if opening is None:
                continue
            result = _argument(ts, values, opening, matched, names[1])
        except ValueError as exc:
            result = dict(kind="error", reason=str(exc))
        yield site | result


def collect_sql(root):
    root = root.resolve()
    inventory = production_inventory(root)
    pending = {p: {t.value for t in ts if t.kind == "ident"}
               for p, ts in inventory.source_tokens.items() if ts is not None}
    names, views, exports = CALLS | {"sqlx"}, {}, {}
    while paths := [p for p in pending if not names.isdisjoint(pending[p])]:
        for p in sorted(paths):
            pending.pop(p)
            production = {t.start for t in inventory.source_tokens[p] if t.kind == "ident"}
            ts = tokens(inventory.source_texts[p])
            try:
                matched = pairs(ts)
            except ValueError as exc:
                raise ValueError(f"{p.relative_to(root)}: {exc}") from exc
            metadata, declarations = scopes(ts, matched)
            aliases, excluded = imports(ts, production, metadata)
            for module in sorted(inventory.modules[p]):
                exports.update(exports_for(ts, metadata, aliases, module))
                views[p, module] = (ts, matched, metadata, declarations | excluded, aliases, production)
        names.update(key[-1] for key, target in exports.items() if target and target[-1] in names)

    sites = {}
    for (p, module), view in sorted(views.items()):
        path = p.relative_to(root).as_posix()
        for row in sql_calls(path, view, module, exports):
            key = path, row["offset"]
            if key in sites and sites[key] != row:
                raise ValueError(f"{path}:{row['line']}: conflicting SQLx resolutions")
            sites[key] = row
    rows = list(sites.values())
    counts = Counter(r["kind"] for r in rows)
    if len(rows) != sum(counts[k] for k in KINDS):
        raise ValueError("unclassified SQLx candidate")
    return dict(counts=dict(candidates=len(rows), **{k: counts[k] for k in KINDS}), rows=rows)


def main(argv=None):
    parser = argparse.ArgumentParser(description="Inventory production SQLx calls without a database.")
    parser.add_argument("--repo-root", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--json-out", type=Path)
    args = parser.parse_args(argv)
    try:
        result = collect_sql(args.repo_root)
        payload = json.dumps(result, ensure_ascii=False, indent=2)
        if args.json_out:
            args.json_out.write_text(payload + "\n", encoding="utf-8")
        else:
            print(payload)
        return int(bool(result["counts"]["error"]))
    except (OSError, ValueError) as exc:
        print(f"ERROR {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())

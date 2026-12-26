import argparse
from collections import Counter
from functools import lru_cache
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
from rust_lex import Token, literal_content, type_arguments_end

CALLS = {"query", "query_as", "query_scalar", "query_with", "query_as_with", "query_scalar_with", "raw_sql"}
KINDS = ("literal", "composed", "nonliteral", "unsupported_kind", "error")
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
WRITES = {("INSERT", "INTO"), ("MERGE", "INTO"), ("DELETE", "FROM")}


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
            part += end[0] if part == '"' else ""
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
        return dict(kind="unsupported_kind", reason="SQL batch", statement=sql)
    if head in UTILITY:
        return dict(kind="unsupported_kind", reason=f"utility: {head}", statement=sql)
    if head not in PREPARABLE:
        raise ValueError("unknown SQL statement kind")
    return dict(kind="literal", sql=sql)


def written_tables(row):
    tables = set()
    for sql in (*row.get("sqls", ()), *row.get("statements", ()), row.get("sql") or row.get("statement") or ""):
        parts = [*_sql_parts(sql), ""]
        words = [part.upper() for part in parts]
        for i, word in enumerate(pairwise(words)):
            if word in WRITES or word[0] == "TRUNCATE" or (
                    word[0] == "UPDATE" and words[i - 1] not in {"FOR", "KEY", "DO", "THEN"}):
                i += 1
                while words[i] in {"INTO", "FROM", "TABLE", "ONLY"} or words[i + 1:i + 2] == ["."]:
                    i += 1 + (words[i + 1] == ".")
                quoted = parts[i].startswith('"')
                tables.add(parts[i][1:-1].replace('""', '"') if quoted else parts[i].lower())
    return tables


class Unresolved(ValueError):
    pass


class Diverges(Exception):
    pass


class Built(Exception):
    pass


KEEPS_TEXT = {"as_str", "to_string", "to_owned", "into", "clone", "as_ref", "into_sql_str"}
WRAPPERS = {"AssertSqlSafe", "from"}
DIVERGES = {"return", "continue", "break", "panic", "unreachable", "bail"}
OPEN, CLOSE = {"(", "[", "{"}, {")", "]", "}"}
MAX_SHAPES = 1024


def _split(items, separator=",", angles=False):
    parts, part, depth = [], [], 0
    for item in items:
        code = item[0].kind == "code"
        if code and item[0].value == separator and not depth:
            parts.append(part)
            part = []
            continue
        depth += code and (item[0].value in OPEN)
        depth -= code and (item[0].value in CLOSE)
        depth += angles and code and (item[0].value == "<") - (item[0].value == ">")
        part.append(item)
    return parts + [part] if part else parts


def _group(items, opening):
    depth = 0
    for i in range(opening, len(items)):
        if items[i][0].kind == "code":
            depth += (items[i][0].value in OPEN) - (items[i][0].value in CLOSE)
        if not depth:
            return i
    raise Unresolved("unbalanced expression")


def _opens(items, i):
    return items[i][0].kind == "code" and items[i][0].value in OPEN


def _is(items, i, *values):
    return len(items) >= i + len(values) and all(
        items[i + n][0].kind == "code" and items[i + n][0].value == value for n, value in enumerate(values))


class Source:
    def __init__(self, path, module, view):
        self.path, self.module = path, module
        self.ts, self.matched, self.metadata, _, self.aliases, self.production = view
        self.values = [t.value if t.kind == "code" else "" for t in self.ts]
        self.fns, self.consts, self.macros = {}, {}, {}
        values, matched = self.values, self.matched
        for i, value in enumerate(values[:-2]):
            name = values[i + 1]
            if self.ts[i].start not in self.production:
                continue
            if value == "fn" and name.isidentifier():
                opening = i + 2
                if values[opening] == "<":
                    opening = type_arguments_end(values, opening)
                if values[opening] != "(":
                    continue
                body = matched[opening] + 1
                while values[body] not in {"{", ";"}:
                    body = matched[body] + 1 if body in matched else body + 1
                if values[body] == "{":
                    self.fns.setdefault(name, []).append((opening, body))
            elif value in {"const", "static"} and values[i + 2] == ":":
                self.consts.setdefault(name, []).append(i)
            elif value == "macro_rules" and name == "!":
                self.macros.setdefault(values[i + 2], []).append(i + 3)

    def items(self, start, end):
        return [(self.ts[i], i) for i in range(start, end)]

    def until(self, start, stop):
        i = start
        while self.values[i] not in stop:
            i = self.matched[i] + 1 if i in self.matched else i + 1
        return i

    def encloses(self, declaration, position):
        scope = self.metadata[declaration][0]
        return self.metadata[position][0][:len(scope)] == scope

    def reads(self, n):
        """Whether naming a variable at ``n`` leaves its text as it was."""
        values = self.values
        if values[n - 1] in {".", "::", "let"} or values[n - 2:n] == ["let", "mut"]:
            return True
        if values[n + 1] == ".":
            return values[n + 2] in KEEPS_TEXT
        opening = max(start for start, end in self.matched.items() if start < n < end)
        callee, before = values[opening - 1], values[n - 1 - (values[n - 1] == "&")]
        return (before in {"(", ","} and values[n + 1] in {")", ","} and values[opening] == "("
                and (callee.islower() or callee in {">", *WRAPPERS}))

    def qualified(self, position, name):
        return (*self.module, *self.aliases.contexts.get(self.metadata[position][0], ()), name)

    def params(self, opening):
        names = []
        for part in _split(self.items(opening + 1, self.matched[opening]), angles=True):
            colon = next((n for n in range(len(part)) if _is(part, n, ":")), 0)
            names.append(part[colon - 1][0].value if colon else "self")
        return names


class Shapes:
    """Expand SQL text assembled from constants, macros, branches and literal arguments."""

    def __init__(self, sources, load, exports):
        self.sources, self.load, self.exports, self.active = sources, load, exports, []
        self.chosen = {}

    def choose(self, options, *key):
        if not options:
            raise Unresolved("no production source for the SQL text")
        index, _ = self.chosen.setdefault(key, (0, len(options)))
        return options[index]

    def every(self, run, *site):
        found, self.chosen = set(), {}
        while True:
            self.active.clear()
            try:
                found.add(run(*site))
            except Diverges:
                pass
            if len(found) > MAX_SHAPES:
                raise Unresolved("too many SQL shapes")
            chosen = list(self.chosen.items())
            while chosen and chosen[-1][1][0] + 1 == chosen[-1][1][1]:
                chosen.pop()
            if not chosen:
                return found
            key, (index, size) = chosen.pop()
            self.chosen = dict(chosen) | {key: (index + 1, size)}

    def site(self, source, start, end, position):
        body = next((m for ms in source.macros.values() for m in ms if m < position < source.matched[m]), None)
        items = source.items(start, end)
        if body is None:
            return self.text(items, source, position, {})
        calls = list(self.callers(source, source.values[body - 1], macro=True))
        caller, i = self.choose(calls, "macro", source.path, body)
        arm, bound = self.arm(source, body, caller.items(i + 3, caller.matched[i + 2]))
        if not arm[0][1] < position < arm[-1][1]:
            raise Diverges
        return self.text(self.bind(items, bound), caller, i, {})

    def text(self, items, source, at, env):
        while _is(items, 0, "&"):
            items = items[1:]
        if items and _is(items, len(items) - 1, ","):
            items = items[:-1]
        if not items:
            raise Unresolved("empty expression")
        token, position = items[0]
        at = position if position is not None else at
        if token.kind == "literal":
            return self.methods(literal_content(token.value, strict=True), items[1:], source, at, env)
        if token.value in OPEN:
            end = _group(items, 0)
            inner = items[1:end]
            if token.value == "{":
                return self.methods(self.block(inner, source, at, env), items[end + 1:], source, at, env)
            if token.value == "(":
                return self.methods(self.text(inner, source, at, env), items[end + 1:], source, at, env)
        if token.value in {"if", "match"}:
            return self.branches(items, source, at, env)
        if re.fullmatch(r"\d[\d_]*", token.value) and len(items) == 1:
            return token.value.replace("_", "")
        i = 1
        while _is(items, i, "::") and items[i + 1][0].value.isidentifier():
            i += 2
        names = [items[n][0].value for n in range(0, i, 2)]
        if not names[-1].isidentifier():
            raise Unresolved(f"unsupported expression: {token.value}")
        if names[-1] in DIVERGES:
            raise Diverges
        if _is(items, i, "!"):
            end = _group(items, i + 1)
            found = self.macro(names[-1], items[i + 2:end], source, at, env)
        elif _is(items, i, "("):
            end = _group(items, i)
            args = _split(items[i + 1:end])
            if names[-1] in WRAPPERS and len(args) == 1:
                found = self.text(args[0], source, at, env)
            else:
                found = self.function(names, args, source, at, env)
        elif _is(items, i, ".") and _is(items, i + 2, "(", ")") and items[i + 1][0].value not in KEEPS_TEXT:
            end = i + 3
            found = self.function([items[i + 1][0].value], [[]], source, at, env, method=True)
        else:
            end, found = i - 1, self.name(names, source, at, env)
        return self.methods(found, items[end + 1:], source, at, env)

    def methods(self, found, rest, source, at, env):
        while rest:
            if _is(rest, 0, "?") or _is(rest, 0, ".", "await"):
                rest = rest[1 + _is(rest, 0, "."):]
                continue
            if not _is(rest, 0, ".") or not _is(rest, 2, "("):
                raise Unresolved("unsupported expression tail")
            end = _group(rest, 2)
            name, args = rest[1][0].value, _split(rest[3:end])
            if name == "replace" and len(args) == 2:
                old, new = (self.text(arg, source, at, env) for arg in args)
                found = found.replace(old, new)
            elif name not in KEEPS_TEXT or args:
                raise Unresolved(f"unsupported method: {name}")
            rest = rest[end + 1:]
        return found

    def block(self, items, source, at, env):
        statements = _split(items, ";")
        if not statements or _is(items, len(items) - 1, ";"):
            if statements and statements[-1][0][0].value in DIVERGES:
                raise Diverges
            raise Unresolved("block without a value")
        return self.text(statements[-1], source, at, env)

    def arms(self, items):
        i = 1
        while not _is(items, i, "{"):
            i = _group(items, i) + 1 if _opens(items, i) else i + 1
        end = _group(items, i)
        if _is(items, 0, "if"):
            if not _is(items, end + 1, "else"):
                raise Unresolved("if without else")
            return [items[i:end + 1], items[end + 2:]], []
        cursor, results = i + 1, []
        while cursor < end:
            while not _is(items, cursor, "=>"):
                cursor = _group(items, cursor) + 1 if _opens(items, cursor) else cursor + 1
            start = cursor = cursor + 1
            if _is(items, start, "{"):
                cursor = _group(items, start) + 1
            while cursor < end and not _is(items, start, "{") and not _is(items, cursor, ","):
                cursor = _group(items, cursor) + 1 if _opens(items, cursor) else cursor + 1
            results.append(items[start:cursor])
            cursor += _is(items, cursor, ",")
        return results, items[end + 1:]

    def branch(self, items, source, at):
        results, rest = self.arms(items)
        return self.choose(results, *self.condition(items, source, at)), rest

    def condition(self, items, source, at):
        """One path answers the same plain ``if`` condition the same way."""
        end = next(n for n in range(len(items)) if _is(items, n, "{"))
        text = " ".join(t.value for t, _ in items[:end])
        where = (at,) if not text.startswith("if ") or " let " in text else (self.enclosing(source, at)[0], text)
        return "branch", source.path, *where, *(key for key in self.active if key[0] in {"fn", "walk"})

    def branches(self, items, source, at, env):
        result, rest = self.branch(items, source, at)
        return self.methods(self.text(result, source, at, env), rest, source, at, env)

    def macro(self, name, args, source, at, env):
        if name == "concat":
            return "".join(self.text(part, source, at, env) for part in _split(args))
        if name == "format":
            return self.format(_split(args), source, at, env)
        if name in DIVERGES:
            raise Diverges
        where, body = self.declared("macros", (name,), source, at)
        arm, bound = self.arm(where, body, args)
        return self.text([(t, None) for t, _ in self.bind(arm[1:-1], bound)], source, at, env)

    def format(self, args, source, at, env):
        named = {part[0][0].value: part[2:] for part in args[1:] if _is(part, 1, "=")}
        positional = iter([part for part in args[1:] if not _is(part, 1, "=")])

        def fill(match):
            name = match[1]
            if name is None:
                return match[0][0]
            if name == "":
                return self.text(next(positional), source, at, env)
            if not name.isidentifier():
                raise Unresolved(f"unsupported format argument: {name}")
            return self.text(named.get(name, [(Token(name, 0, 0), None)]), source, at, env)
        return re.sub(r"\{\{|\}\}|\{([^{}]*)\}", fill, self.text(args[0], source, at, env))

    def arm(self, source, body, args):
        cursor, end = body + 1, source.matched[body]
        while cursor < end:
            close = source.matched[cursor]
            opening = source.until(close + 1, OPEN)
            bound = self.match(source.items(cursor + 1, close), args)
            if bound is not None:
                return source.items(opening, source.matched[opening] + 1), bound
            cursor = source.matched[opening] + 1
            cursor += source.values[cursor] == ";"
        raise Unresolved("no matching macro arm")

    def match(self, pattern, args):
        bound, i, j = {}, 0, 0
        while i < len(pattern):
            if _is(pattern, i, "$", "("):
                i = _group(pattern, i + 1) + 2
            elif _is(pattern, i, "$"):
                name, kind, i = pattern[i + 1][0].value, pattern[i + 3][0].value, i + 4
                start = j
                while j < len(args) and not _is(args, j, ","):
                    j = _group(args, j) + 1 if _opens(args, j) else j + 1
                if start == j or kind == "literal" and [t.kind for t, _ in args[start:j]] != ["literal"]:
                    return None
                bound[name] = args[start:j]
            elif j < len(args) and args[j][0].value == pattern[i][0].value:
                i, j = i + 1, j + 1
            else:
                return None
        return bound if j == len(args) or _is(args, j, ",") and j + 1 == len(args) else None

    def bind(self, items, bound):
        result, i = [], 0
        while i < len(items):
            if _is(items, i, "$", "crate"):
                i += 1
            elif _is(items, i, "$") and i + 1 < len(items) and items[i + 1][0].value in bound:
                result += bound[items[i + 1][0].value]
                i += 2
            else:
                result.append(items[i])
                i += 1
        return result

    def absolute(self, names, source, at):
        scope, own, paths = source.metadata[at][0], source.qualified(at, names[0]), [names]
        declared = [row[0] for row in source.fns.get(names[0], [])] + source.consts.get(names[0], [])
        if len(names) == 1 and own not in {source.qualified(row, names[0]) for row in declared}:
            paths += [(*path, *names) for within, path in source.aliases.globs if scope[:len(within)] == within]
        found = [resolve(path, scope, source.aliases, module=source.module, exports=self.exports) for path in paths]
        return {tuple(path) for path in found} | {(*own[:-1], *path) for path in found}

    def declared(self, kind, names, source, at, method=False):
        local = getattr(source, kind).get(names[-1], []) if len(names) == 1 else []
        position = (lambda row: row[0]) if kind == "fns" else (lambda row: row)
        local = [row for row in local if source.encloses(position(row) - (kind == "macros"), at)]
        if local:
            return source, max(local, key=lambda row: len(source.metadata[position(row)][0]))
        targets = self.absolute(names, source, at)
        rows = [(other, row) for other in self.load(names[-1])
                for row in getattr(other, kind).get(names[-1], [])]
        exact = [(other, row) for other, row in rows
                 if other.qualified(position(row), names[-1]) in targets]
        if method:
            exact = [(other, row) for other, row in rows
                     if other.path == source.path and other.params(row[0])[:1] == ["self"]]
        rows = exact or rows
        if len({(other.path, position(row)) for other, row in rows}) != 1:
            raise Unresolved(f"{len(rows)} definitions for {'::'.join(names)}")
        return rows[0]

    def name(self, names, source, at, env):
        name = names[-1]
        if len(names) == 1:
            local = self.local(name, source, at, env)
            if local is not None:
                return local
        where, i = self.declared("consts", names, source, at)
        start = where.until(i + 2, {"="}) + 1
        return self.once(("const", where.path, i), lambda: self.text(
            where.items(start, where.until(start, {";"})), where, i, {}))

    def once(self, key, evaluate):
        if key in self.active:
            raise Unresolved("recursive SQL expression")
        self.active.append(key)
        try:
            return evaluate()
        finally:
            self.active.pop()

    def local(self, name, source, at, env):
        values = source.values
        function = max((row for rows in source.fns.values() for row in rows
                        if row[1] < at < source.matched[row[1]]), default=None)
        if function is None:
            return None
        for start in range(at - 1, function[1], -1):
            if values[start] not in {"let", "for"} or not source.encloses(start, at):
                continue
            stop = source.until(start + 1, {"=", ";", ":", "in"})
            pattern = [item for item in source.items(start + 1, stop) if item[0].value != "mut"]
            if name not in {t.value for t, _ in pattern}:
                continue
            if values[start] == "for":
                body = source.until(stop + 1, {"{"})
                if body in source.metadata[at][0]:
                    return self.text(self.project(pattern, name, self.row(
                        source.items(stop + 1, body), source, start)), source, start, env)
                continue
            equal = source.until(stop, {"=", ";"})
            end = source.until(equal, {";"})
            if end > at:
                continue
            value = source.items(equal + 1, end)
            return self.reaching(name, source, end, at, env, [(start, lambda: self.bound(
                pattern, name, value, source, start, env))] if value else [])
        params = source.params(function[0])
        if name not in params:
            return None
        return self.reaching(name, source, function[1], at, env, [(function[0], lambda: env[name] if name in env
                                                                  else self.passed(name, params, source, function[0]))])

    def reaching(self, name, source, start, at, env, reached):
        """Choose among the texts ``name`` can hold at ``at``: its binding's and each later assignment's."""
        values, scope = source.values, source.metadata[at][0]
        loops = [source.until(n, {"{"}) for n in range(start, at) if values[n] in {"loop", "while", "for"}]
        limit = max([at, *(source.matched[body] for body in loops if body in scope)])
        for n in range(start, limit):
            if values[n] != name or n == at:
                continue
            if values[n - 1] in {";", "{", "}", "=>"} and values[n + 1] == "=" != values[n + 2]:
                end = source.until(n + 2, {";", "}", ","})
                if end > at == limit:
                    continue
                if end < at and source.encloses(n, at):
                    reached = []
                reached = [*reached, (n, lambda n=n, end=end: self.text(source.items(n + 2, end), source, n, env))]
            elif not source.reads(n):
                raise Unresolved(f"{name} may change before the call")
        calls = [key for key in self.active if key[0] in {"fn", "walk"}]
        n, evaluate = self.choose(reached, "value", source.path, *(n for n, _ in reached), *calls)
        return self.once(("value", source.path, n, name), evaluate)

    def bound(self, pattern, name, value, source, at, env):
        while len(pattern) > 1 and value[0][0].value in {"if", "match"}:
            value, _ = self.branch(value, source, value[0][1])
            if value[0][0].value in DIVERGES:
                raise Diverges
        return self.text(self.project(pattern, name, value), source, at, env)

    def passed(self, name, params, source, opening):
        owner = next(source.values[n + 1] for n in range(opening, -1, -1) if source.values[n] == "fn")
        calls = list(self.callers(source, owner, at=opening, method=params[0] == "self", arity=len(params)))
        caller, i, args = self.choose(calls, "caller", source.path, opening)
        return self.text(args[params.index(name)], caller, i, {})

    def project(self, pattern, name, value):
        if len(pattern) == 1:
            return value
        if not (_is(pattern, 0, "(") and _is(value, 0, "(")):
            raise Unresolved(f"unsupported binding for {name}")
        index = next((n for n, part in enumerate(_split(pattern[1:-1])) if [t.value for t, _ in part] == [name]), None)
        fields = _split(value[1:_group(value, 0)])
        if index is None or index >= len(fields):
            raise Unresolved(f"unsupported binding for {name}")
        return fields[index]

    def row(self, items, source, loop):
        while _is(items, 0, "&"):
            items = items[1:]
        if len(items) == 1 and items[0][0].kind == "code":
            source, i = self.declared("consts", (items[0][0].value,), source, loop)
            start = source.until(i + 2, {"="}) + 1
            items = source.items(start, source.until(start, {";"}))
        if not _is(items, 0, "[") or _group(items, 0) + 1 != len(items):
            raise Unresolved("loop over a runtime collection")
        return self.choose(_split(items[1:-1]), "row", source.path, loop)

    def callers(self, source, name, at=None, macro=False, method=False, arity=0):
        target = None if macro else source.qualified(at, name)
        for caller in self.load(name):
            values = caller.values
            for i, value in enumerate(values):
                if value != name or caller.ts[i].start not in caller.production or values[i - 1] == "fn":
                    continue
                if macro:
                    if values[i + 1] == "!" and values[i - 1] != "!":
                        yield caller, i
                    continue
                opening = call_arguments(values, i)
                if opening is None:
                    continue
                args = _split(caller.items(opening + 1, caller.matched[opening]))
                start = i
                while values[start - 1] == "::" and values[start - 2].isidentifier():
                    start -= 2
                if values[start - 1] == ".":
                    if method and len(args) + 1 == arity:
                        yield caller, i, [[], *args]
                elif target in self.absolute(values[start:i + 1:2], caller, i) and len(args) == arity:
                    yield caller, i, args

    def function(self, names, args, source, at, env, method=False):
        where, (opening, body) = self.declared("fns", names, source, at, method)
        params, closing = where.params(opening), where.matched[body]
        if len(params) != len(args):
            raise Unresolved(f"unsupported call: {'::'.join(names)}")
        used = {t.value for t, _ in where.items(body, closing) if t.kind == "code"} | {
            name for t, _ in where.items(body, closing) if t.kind == "literal"
            for name in re.findall(r"\{(\w+)\}", t.value)}
        bound = {name: self.text(arg, source, at, env) for name, arg in zip(params, args)
                 if name in used and name != "self"}
        return self.once(("fn", where.path, opening, at), lambda: self.block(
            where.items(body + 1, closing), where, closing - 1, bound))


    def built(self, source, position):
        """SQL text of one path from ``QueryBuilder::new`` to its first ``build``."""
        self.sql, self.binds, self.origin = None, 0, (source.path, position)
        function = self.enclosing(source, position)
        while not any(value.startswith("build") and source.values[n - 1] == "."
                      for n, value in enumerate(source.values[function[1]:source.matched[function[1]]], function[1])):
            owner = next(source.values[n + 1] for n in range(function[0], -1, -1) if source.values[n] == "fn")
            calls = list(self.callers(source, owner, at=function[0], arity=len(source.params(function[0]))))
            source, position, _ = self.choose(calls, "caller", source.path, function[0])
            function = self.enclosing(source, position)
        try:
            self.walk(source.items(function[1] + 1, source.matched[function[1]]), source, {}, position)
        except Built:
            return self.sql
        raise Diverges

    def enclosing(self, source, position):
        return max(row for rows in source.fns.values() for row in rows
                   if row[1] < position < source.matched[row[1]])

    def concerns(self, items, frame, target):
        return any(position == target or token.kind == "code" and token.value in frame for token, position in items)

    def walk(self, items, source, frame, target=None):
        i = 0
        while i < len(items):
            token, at = items[i]
            if token.kind != "code":
                i += 1
            elif token.value in {"if", "match", "for", "while"}:
                body = i + 1
                while not _is(items, body, "{"):
                    body = _group(items, body) + 1 if _opens(items, body) else body + 1
                end = _group(items, body)
                while _is(items, end + 1, "else"):
                    end = next(n for n in range(end + 1, len(items)) if _is(items, n, "{"))
                    end = _group(items, end)
                if self.concerns(items[i:end + 1], frame, target):
                    if token.value in {"for", "while"}:
                        chosen = self.choose([[], items[body + 1:_group(items, body)]], "loop", source.path, at)
                    else:
                        whole = items[i:end + 1]
                        if token.value == "if" and not _is(items, _group(items, body) + 1, "else"):
                            whole = whole + [(Token("else", 0, 0), None), (Token("{", 0, 0), None), (Token("}", 0, 0), None)]
                        chosen = self.choose(self.arms(whole)[0], *self.condition(whole, source, at))
                    self.walk(chosen, source, frame, target)
                i = end + 1
            elif token.value == "return":
                raise Diverges
            elif token.value == "QueryBuilder" and "new" in {t.value for t, _ in items[i:i + 8]} and _is(items, i + 1, "::"):
                opening = next(n for n in range(i, len(items)) if _is(items, n, "("))
                end = _group(items, opening)
                if (source.path, at) != self.origin:
                    frame.pop(self.binding(items, i, None), None)
                    i = end + 1
                    continue
                self.sql = self.text(items[opening + 1:end], source, at, {})
                frame[self.binding(items, i)] = None
                i = self.chain(items, end + 1, source, frame, None)
            elif token.value in frame and _is(items, i + 1, "."):
                i = self.chain(items, i + 1, source, frame, token.value)
            elif _is(items, i + 1, "(") and not _is(items, i - 1, ".") and token.value.isidentifier():
                i = self.enter(items, i, source, frame, target)
            else:
                i += 1

    def binding(self, items, i, unbound="query"):
        while i and not _is(items, i, "=") and not _is(items, i, ";"):
            i -= 1
        if not _is(items, i, "="):
            return unbound
        while _is(items, i, "=") or items[i][0].value in {"<", ">", "Postgres", "QueryBuilder", ":"}:
            i -= 1
        return items[i][0].value

    def chain(self, items, i, source, frame, alias):
        while _is(items, i, "."):
            name, at = items[i + 1][0].value, items[i + 1][1]
            if name.startswith("build"):
                raise Built
            opening = i + 2
            if not _is(items, opening, "("):
                raise Unresolved(f"unsupported builder call: {name}")
            end = _group(items, opening)
            if name == "push":
                self.sql += self.text(items[opening + 1:end], source, at, {})
            elif name == "push_bind":
                self.binds += 1
                self.sql += f"${self.binds}"
            else:
                raise Unresolved(f"unsupported builder call: {name}")
            i = end + 1
        return i

    def enter(self, items, i, source, frame, target):
        """Follow the builder into a closure or function that receives or returns it."""
        name, at = items[i]
        end = _group(items, i + 1)
        args = _split(items[i + 2:end])
        closure = frame.get(name.value)
        if closure:
            body, parameter, where, outer = closure
            self.walk(body, where, {**outer, parameter: None})
            return end + 1
        passed = next((n for n, arg in enumerate(args) if arg and arg[-1][0].value in frame
                       and _is(arg, 0, "&") and frame[arg[-1][0].value] is None), None)
        if passed is None and position_of(items, i, end, target) is None:
            return i + 2
        if name.value[:1].isupper():
            return i + 2
        where, (opening, body) = self.declared("fns", (name.value,), source, at)
        params, inner = where.params(opening), {}
        if passed is not None:
            inner[params[passed]] = None
        for parameter, arg in zip(params, args):
            if _is(arg, 0, "|"):
                close = next(n for n in range(1, len(arg)) if _is(arg, n, "|"))
                inner[parameter] = (arg[close + 1:], arg[1][0].value, source, frame)
        self.once(("walk", where.path, opening, at), lambda: self.walk(
            where.items(body + 1, where.matched[body]), where, inner))
        if passed is None:
            frame[self.binding(items, i)] = None
        return end + 1


def position_of(items, start, end, target):
    return next((n for n in range(start, end) if target is not None and items[n][1] == target), None)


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
    return dict(kind="nonliteral", reason="first argument is not a direct literal", argument=arg_name,
                span=(start, end))


def _typed(sql, source, opening):
    """Declare JSON binds the way SQLx does when it prepares the statement."""
    cursor, index = source.matched[opening] + 1, 0
    while source.values[cursor:cursor + 3] == [".", "bind", "("]:
        index += 1
        if source.values[cursor + 3] == "Json":
            sql = re.sub(rf"\${index}(?![0-9]|::)", f"${index}::JSONB", sql)
        cursor = source.matched[cursor + 2] + 1
    return sql


def _compose(row, shapes, source, position, opening=None):
    try:
        if opening is None:
            found = sorted(shapes.every(shapes.built, source, position))
        else:
            found = sorted(_typed(text, source, opening) for text in
                           shapes.every(shapes.site, source, *row.pop("span"), position))
        if not found:
            raise Unresolved("no SQL shape")
        kinds = [classify_sql(text) for text in found]
    except (Unresolved, LookupError, StopIteration) as exc:
        return row | dict(reason=f"unresolved: {exc}")
    except ValueError as exc:
        return row | dict(kind="error", reason=str(exc))
    sqls = [kind["sql"] for kind in kinds if "sql" in kind]
    row = row | dict(kind="composed" if sqls else "unsupported_kind", sqls=sqls,
                     reason="; ".join(sorted({kind["reason"] for kind in kinds if "sql" not in kind})),
                     statements=[kind["statement"] for kind in kinds if "sql" not in kind])
    return {key: value for key, value in row.items() if value}


def sql_calls(path, view, module, exports, shapes):
    ts, matched, metadata, excluded, aliases, production = view
    values = [t.value for t in ts]
    excluded = excluded | inert_tokens(values, matched)
    for i, token in enumerate(ts[:-1]):
        builder = token.value == "QueryBuilder" and values[i + 1] == "::" and "new" in values[i + 2:i + 8]
        if (i in excluded or token.start not in production or not token.value.isidentifier()
                or not builder and values[i + 1] != "(" and values[i + 1:i + 3] != ["::", "<"]):
            continue
        start = i
        while (start >= 2 and values[start - 1] == "::" and values[start - 2].isidentifier()
               and values[start - 2] not in {"return", "yield", "break", "if", "match", "in", "while"}):
            start -= 2
        if start and values[start - 1] == ".":
            continue
        scope, function = metadata[i]
        if builder:
            site = dict(path=path, offset=token.start, line=token.line, function=function, call="sqlx::QueryBuilder")
            unresolved = dict(kind="nonliteral", reason="runtime builder", argument="QueryBuilder")
            yield site | _compose(unresolved, shapes, shapes.sources(path, module), i)
            continue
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
        if result["kind"] == "nonliteral":
            result = _compose(result, shapes, shapes.sources(path, module), i, opening)
        yield site | result


def collect_sql(root, inventory=None):
    root = root.resolve()
    inventory = inventory or production_inventory(root)
    idents = {p: {t.value for t in ts if t.kind == "ident"}
              for p, ts in inventory.source_tokens.items() if ts is not None}
    pending, names, views, exports = set(idents), CALLS | {"sqlx"}, {}, {}

    @lru_cache(maxsize=None)
    def lexed(p):
        production = {t.start for t in inventory.source_tokens[p] if t.kind == "ident"}
        ts = tokens(inventory.source_texts[p])
        try:
            matched = pairs(ts)
        except ValueError as exc:
            raise ValueError(f"{p.relative_to(root)}: {exc}") from exc
        metadata, declarations = scopes(ts, matched)
        aliases, excluded = imports(ts, production, metadata)
        return ts, matched, metadata, declarations | excluded, aliases, production

    while paths := [p for p in pending if not names.isdisjoint(idents[p])]:
        for p in sorted(paths):
            pending.remove(p)
            view = lexed(p)
            for module in sorted(inventory.modules[p]):
                exports.update(exports_for(view[0], view[2], view[4], module))
                views[p, module] = view
        names.update(key[-1] for key, target in exports.items() if target and target[-1] in names)

    @lru_cache(maxsize=None)
    def source(p, module):
        return Source(p.relative_to(root).as_posix(), module, lexed(p))

    @lru_cache(maxsize=None)
    def naming(name):
        return [source(p, module) for p in sorted(idents) if name in idents[p]
                for module in sorted(inventory.modules[p])]

    shapes, sites = Shapes(lambda path, module: source(root / path, module), naming, exports), {}
    for (p, module), view in sorted(views.items()):
        path = p.relative_to(root).as_posix()
        for row in sql_calls(path, view, module, exports, shapes):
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

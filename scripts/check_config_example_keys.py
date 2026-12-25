from __future__ import annotations

import re
import sys
from functools import lru_cache
from pathlib import Path

import yaml

from scripts.check_test_env_lock_references import absolute, block, use_paths
from scripts.rust_lex import literal_content, pairs, tokens, type_arguments_end


ROOT = Path(__file__).resolve().parents[1]
SOURCE = Path("src/config.rs")
EXAMPLE = Path("agentdesk.example.yaml")
SHAPE_OVERRIDES = {"from", "try_from", "transparent", "remote", "tag", "content", "untagged"}
ASCII_UPPER = str.maketrans("abcdefghijklmnopqrstuvwxyz", "ABCDEFGHIJKLMNOPQRSTUVWXYZ")
ASCII_LOWER = str.maketrans("ABCDEFGHIJKLMNOPQRSTUVWXYZ", "abcdefghijklmnopqrstuvwxyz")


def field_case(name: str, rule: str | None) -> str:
    if rule in (None, "lowercase", "snake_case"):
        return name
    if rule in ("UPPERCASE", "SCREAMING_SNAKE_CASE"):
        return name.translate(ASCII_UPPER)
    if rule in ("kebab-case", "SCREAMING-KEBAB-CASE"):
        name = name.replace("_", "-")
        return name.translate(ASCII_UPPER) if rule.startswith("SCREAMING") else name
    if rule in ("PascalCase", "camelCase"):
        pascal = "".join(part[:1].translate(ASCII_UPPER) + part[1:] for part in name.split("_"))
        return pascal[:1].translate(ASCII_LOWER) + pascal[1:] if rule == "camelCase" else pascal
    raise ValueError(f"unsupported Serde rename_all rule {rule!r}")


class RustConfigKeys:
    def __init__(self, source: str):
        parsed = tokens(source)
        self.values = [token.value for token in parsed]
        self.groups = pairs(parsed)
        self.items, self.imports = {}, []
        for attrs, pos in self.declarations():
            if self.values[pos] in {"struct", "enum", "type"}:
                self.items.setdefault(self.values[pos + 1], []).append((attrs, pos))
            elif self.values[pos] == "use":
                self.imports.extend(use_paths(" ".join(self.values[pos + 1:self.values.index(";", pos)])))

    def declarations(self):
        start = 0
        while start < len(self.values):
            attrs, start = self.attributes(start)
            start = self.visible_item(start)
            yield attrs, start
            start = self.groups.get(start, start) + 1

    def parts(self, start: int, end: int, *, fields: bool = False):
        cursor = start
        while cursor < end:
            if cursor in self.groups:
                cursor = self.groups[cursor] + 1
            elif fields and self.values[cursor] == "<":
                cursor = type_arguments_end(self.values, cursor)
            elif self.values[cursor] == ",":
                if start < cursor:
                    yield start, cursor
                start = cursor = cursor + 1
            else:
                cursor += 1
        if start < end:
            yield start, end

    def attributes(self, start: int):
        attrs = []
        while self.values[start:start + 2] == ["#", "["]:
            end = self.groups[start + 1]
            attrs.append((start + 2, end))
            start = end + 1
        return attrs, start

    def visible_item(self, start: int) -> int:
        return self.groups.get(start + 1, start) + 1 if self.values[start:start + 1] == ["pub"] else start

    def serde_options(self, attrs):
        for start, end in attrs:
            if self.values[start:start + 1] == ["cfg_attr"] and "serde" in self.values[start + 1:end]:
                raise ValueError("conditional Serde attributes have no single example key")
            if self.values[start:start + 2] == ["serde", "("]:
                yield from self.parts(start + 2, end - 1)

    def deserialization_name(self, options, key: str) -> str | None:
        names = []
        for start, end in ((a, b) for a, b in options if self.values[a] == key):
            spec = self.values[start + 1:end]
            if len(spec) == 2 and spec[0] == "=":
                names.append(literal_content(spec[1], strict=True))
            elif spec[:1] == ["("] and spec[-1:] == [")"]:
                for arg_start, arg_end in self.parts(start + 2, end - 1):
                    direction, equals, literal = self.values[arg_start:arg_end]
                    if equals != "=" or direction not in {"serialize", "deserialize"}:
                        raise ValueError(f"invalid Serde {key} option")
                    if direction == "deserialize":
                        names.append(literal_content(literal, strict=True))
            else:
                raise ValueError(f"unsupported Serde {key} option")
        if len(names) > 1:
            raise ValueError(f"ambiguous Serde {key} for deserialization")
        return next(iter(names), None)

    def fields(self, name, parents=(), *, nested=False):
        if name in parents:
            raise ValueError(f"recursive Serde flatten of {name}")
        items = self.items.get(name, [])
        if len(items) != 1:
            raise ValueError(f"expected one top-level named struct {name}, found {len(items)}")
        attrs, pos = items[0]
        v, opening = self.values, pos + 2
        if v[pos] == "type" and nested and v[opening] == "=":
            return {None: "".join(v[opening + 1:v.index(";", opening)])}
        if v[opening:opening + 1] != ["{"]:
            raise ValueError(f"{name} must be a named-field struct without type parameters")
        if not any(v[start] == "derive" and "Deserialize" in v[start:end] for start, end in attrs):
            if nested:
                wire = block(" ".join(v), rf"impl < ' de > Deserialize < ' de > for {name}\b")
                body = block(wire, r"fn deserialize\b")
                delegates = re.findall(r"(\w+) :: deserialize \( deserializer \)", body)
                if len(delegates) == 1:
                    return RustConfigKeys(body).fields(delegates[0], nested=True)
            raise ValueError(f"{name} must derive Deserialize to infer its example keys")
        options = list(self.serde_options(attrs))
        shapes = SHAPE_OVERRIDES & {v[start] for start, _ in options}
        if nested and v[pos] == "enum" and not shapes:
            return {None: "String"}
        if nested and shapes == {"untagged"} and v[pos] == "enum":
            arms = [v[a:b] for a, b in self.parts(opening + 1, self.groups[opening])]
            if len(arms) == 2 and arms[0][1:] == ["(", "String", ")"] and (
                arms[1][1:4] == ["(", "Box", "<"] and arms[1][-2:] == [">", ")"]):
                return {None: "str-or<" + "".join(arms[1][4:-2]) + ">"}
        transparent = nested and shapes == {"transparent"}
        if shapes and not transparent:
            raise ValueError(f"{name}: unsupported Serde mapping shape: {', '.join(sorted(shapes))}")
        rule = self.deserialization_name(options, "rename_all")
        fields = {}
        for start, end in self.parts(opening + 1, self.groups[opening], fields=True):
            attrs, field = self.attributes(start)
            field = self.visible_item(field)
            if field + 2 >= end or not v[field].isidentifier() or v[field + 1] != ":":
                raise ValueError(f"{name}: expected a named Rust field")
            options = list(self.serde_options(attrs))
            flags = {v[a] for a, _ in options}
            ty = "".join(v[field + 2:end])
            if flags & {"skip", "skip_deserializing"} or (ty == "()" and {"deserialize_with", "skip_serializing"} <= flags):
                continue
            if "flatten" in flags:
                child = re.fullmatch(r"(?:Option<(?:self::)?(\w+)>|(?:self::)?(\w+))", ty)
                if not child or flags & {"with", "deserialize_with"}:
                    raise ValueError(f"{name}.{v[field]}: cannot infer Serde flatten keys")
                additions = self.fields(child[1] or child[2], (*parents, name))
            else:
                key = self.deserialization_name(options, "rename")
                wire_type = "custom-wire" if flags & {"with", "deserialize_with"} else ty
                additions = {key if key is not None else field_case(v[field], rule): wire_type}
            if duplicates := fields.keys() & additions.keys():
                raise ValueError(f"{name}: duplicate Serde keys: {', '.join(sorted(duplicates))}")
            fields.update(additions)
        if transparent and len(fields) != 1:
            raise ValueError(f"{name}: transparent mapping needs exactly one field")
        return {None: next(iter(fields.values()))} if transparent else fields

    def keys(self, name="Config"):
        return set(self.fields(name))


def mapping(node, scope, *, dynamic=False):
    if not isinstance(node, yaml.MappingNode) or node.tag != "tag:yaml.org,2002:map":
        raise ValueError(f"{EXAMPLE}: expected a {scope} YAML mapping")
    entries = {}
    for key, value in node.value:
        if not isinstance(key, yaml.ScalarNode) or (not dynamic and key.tag != "tag:yaml.org,2002:str"):
            raise ValueError(f"{EXAMPLE}:{key.start_mark.line + 1}: {scope} keys must be strings")
        if key.value in entries:
            raise ValueError(f"{EXAMPLE}:{key.start_mark.line + 1}: duplicate {scope} key {key.value!r}")
        entries[key.value] = value
    return entries


def yaml_keys(source):
    return set(mapping(yaml.compose(source, Loader=yaml.SafeLoader), "top-level"))


def problems(expected, actual, scope="top-level"):
    return [f"{EXAMPLE}: {direction} {scope} keys: {', '.join(sorted(keys))}"
            for direction, keys in (("missing", expected - actual), ("unknown", actual - expected)) if keys]


def compare(root, document):
    @lru_cache(None)
    def module(owner):
        stem = root / "src" / Path(*owner.split("::")[1:])
        for path in ((stem / "lib.rs",) if owner == "crate" else (stem.with_suffix(".rs"), stem / "mod.rs")):
            if path.is_file():
                return RustConfigKeys(path.read_text(encoding="utf-8"))
        parent, _, name = owner.rpartition("::")
        if parent and (outer := module(parent)):
            for _, i in outer.declarations():
                if outer.values[i:i + 3] == ["mod", name, "{"]:
                    return RustConfigKeys(" ".join(outer.values[i + 3:outer.groups[i + 2]]))

    def resolve(owner, ty, seen):
        source = module(owner)
        if not source or (owner, ty) in seen:
            return set()
        if ty in source.items:
            return {(owner, ty)}
        head, sep, tail = ty.partition("::")
        explicit = [p + sep + tail for p, n in source.imports if n == head]
        choices = explicit or [ty, *(p[:-1] + ty for p, n in source.imports if n == "*" and not sep)]
        found = set()
        for path in choices:
            prefix, _, name = absolute(path, owner.split("::")).rpartition("::")
            found.update(resolve(prefix, name, seen | {(owner, ty)}))
        return found

    errors = []

    def visit(owner, ty, nodes, path):
        if not nodes:
            return
        scope = ".".join(path) or "top-level"
        outer, _, arg = ty.partition("<")
        kind, arg = outer.split("::")[-1], arg[:-1]
        if kind in {"Option", "Box", "str-or"}:
            excluded = {"str-or": "tag:yaml.org,2002:str", "Option": "tag:yaml.org,2002:null"}.get(kind)
            nodes = [n for n in nodes if n.tag != excluded]
            return visit(owner, arg, nodes, path)
        if kind in {"BTreeMap", "HashMap", "Map", "Vec", "BTreeSet", "HashSet"}:
            keyed = kind.endswith("Map")
            if any(not isinstance(n, yaml.MappingNode if keyed else yaml.SequenceNode) for n in nodes):
                raise ValueError(f"{scope}: expected a {kind} collection")
            values = [v for n in nodes for v in (mapping(n, scope, dynamic=True).values() if keyed else n.value)]
            return visit(owner, arg.partition(",")[2] if keyed else arg, values, (*path, "*"))
        matches = resolve(owner, ty, set()) if re.fullmatch(r"\w+(?:::\w+)*", ty) else set()
        if not matches:
            values = [v for n in nodes for v in (n.value if kind == "custom-wire" and isinstance(n, yaml.SequenceNode) else [n])]
            if not path or (kind != "Value" and any(not isinstance(v, yaml.ScalarNode) for v in values)):
                raise ValueError(f"{scope}: cannot resolve mapping type {ty}")
            return
        if len(matches) != 1:
            raise ValueError(f"{scope}: ambiguous Rust type {ty}")
        owner, name = matches.pop()
        fields = module(owner).fields(name, nested=bool(path))
        if not path and not fields:
            raise ValueError(f"{SOURCE}: no deserializable Config keys")
        if None in fields:
            return visit(owner, fields[None], nodes, path)
        rows = [mapping(n, scope) for n in nodes]
        errors.extend(problems(fields.keys(), set().union(*rows), scope))
        for key, child in fields.items():
            visit(owner, child, [r[key] for r in rows if key in r], (*path, key))

    visit("crate::config", "Config", [document], ())
    return errors


def main(root: Path = ROOT) -> int:
    try:
        document = yaml.compose((root / EXAMPLE).read_text(encoding="utf-8"), Loader=yaml.SafeLoader)
        if errors := compare(root, document):
            raise ValueError("\n".join(errors))
    except (OSError, RecursionError, ValueError, yaml.YAMLError) as error:
        print(f"config example keys ERROR: {error}", file=sys.stderr)
        return 1
    print(f"config example keys PASS: {len(document.value)} top-level keys")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

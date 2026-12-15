from __future__ import annotations

import sys
from pathlib import Path

import yaml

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
        if self.values[start:start + 1] == ["pub"]:
            start += 1
            if self.values[start:start + 1] == ["("]:
                start = self.groups[start] + 1
        return start

    def serde_options(self, attrs):
        for start, end in attrs:
            if self.values[start:start + 1] == ["cfg_attr"] and "serde" in self.values[start + 1:end]:
                raise ValueError("conditional Serde attributes have no single example key")
            if self.values[start:start + 2] == ["serde", "("]:
                yield from self.parts(start + 2, end - 1)

    def deserialization_name(self, options, key: str) -> str | None:
        names = []
        for start, end in options:
            if self.values[start] != key:
                continue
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

    def structure(self, name: str):
        matches = []
        cursor = 0
        while cursor < len(self.values):
            attrs, cursor = self.attributes(cursor)
            cursor = self.visible_item(cursor)
            if self.values[cursor:cursor + 2] == ["struct", name]:
                opening = cursor + 2
                if self.values[opening:opening + 1] != ["{"]:
                    raise ValueError(f"{name} must be a named-field struct without type parameters")
                matches.append((attrs, opening + 1, self.groups[opening]))
                cursor = opening
            cursor = self.groups.get(cursor, cursor) + 1
        if len(matches) != 1:
            raise ValueError(f"expected one top-level named struct {name}, found {len(matches)}")
        return matches[0]

    def keys(self, name: str = "Config", parents: tuple[str, ...] = ()) -> set[str]:
        if name in parents:
            raise ValueError(f"recursive Serde flatten of {name}")
        attrs, first, last = self.structure(name)
        if not any(self.values[start:start + 1] == ["derive"] and "Deserialize" in self.values[start:end]
                   for start, end in attrs):
            raise ValueError(f"{name} must derive Deserialize to infer its example keys")
        options = list(self.serde_options(attrs))
        unsupported = SHAPE_OVERRIDES & {self.values[option[0]] for option in options}
        if unsupported:
            raise ValueError(f"{name}: unsupported Serde mapping shape: {', '.join(sorted(unsupported))}")
        rule = self.deserialization_name(options, "rename_all")
        keys: set[str] = set()
        for start, end in self.parts(first, last, fields=True):
            field_attrs, field = self.attributes(start)
            field = self.visible_item(field)
            if field + 2 >= end or not self.values[field].isidentifier() or self.values[field + 1] != ":":
                raise ValueError(f"{name}: expected a named Rust field")
            options = list(self.serde_options(field_attrs))
            flags = {self.values[option[0]] for option in options}
            if flags & {"skip", "skip_deserializing"}:
                continue
            if "flatten" in flags:
                nested = self.values[field + 2:end]
                if nested[:2] == ["Option", "<"] and nested[-1:] == [">"]:
                    nested = nested[2:-1]
                if nested[:2] == ["self", "::"]:
                    nested = nested[2:]
                if len(nested) != 1 or not nested[0].isidentifier() or flags & {"with", "deserialize_with"}:
                    raise ValueError(f"{name}.{self.values[field]}: cannot infer Serde flatten keys; "
                                     "expected a named struct in the same file")
                new_keys = self.keys(nested[0], (*parents, name))
            else:
                renamed = self.deserialization_name(options, "rename")
                new_keys = {renamed if renamed is not None else field_case(self.values[field], rule)}
            if duplicates := keys & new_keys:
                raise ValueError(f"{name}: duplicate Serde keys: {', '.join(sorted(duplicates))}")
            keys.update(new_keys)
        return keys


def yaml_keys(source: str) -> set[str]:
    document = yaml.compose(source, Loader=yaml.SafeLoader)
    if not isinstance(document, yaml.MappingNode) or document.tag != "tag:yaml.org,2002:map":
        raise ValueError(f"{EXAMPLE}: expected a top-level YAML mapping")
    keys: set[str] = set()
    for entry in document.value:
        key = entry[0]
        if not isinstance(key, yaml.ScalarNode) or key.tag != "tag:yaml.org,2002:str":
            raise ValueError(f"{EXAMPLE}:{key.start_mark.line + 1}: top-level keys must be strings")
        if key.value in keys:
            raise ValueError(f"{EXAMPLE}:{key.start_mark.line + 1}: duplicate top-level key {key.value!r}")
        keys.add(key.value)
    return keys


def problems(expected: set[str], actual: set[str]) -> list[str]:
    return [
        f"{EXAMPLE}: {direction} top-level keys: {', '.join(sorted(keys))}"
        for direction, keys in (("missing", expected - actual), ("unknown", actual - expected))
        if keys
    ]


def main(root: Path = ROOT) -> int:
    try:
        expected = RustConfigKeys((root / SOURCE).read_text(encoding="utf-8")).keys()
        if not expected:
            raise ValueError(f"{SOURCE}: no deserializable Config keys")
        actual = yaml_keys((root / EXAMPLE).read_text(encoding="utf-8"))
    except (OSError, ValueError, yaml.YAMLError) as error:
        print(f"config example keys ERROR: {error}", file=sys.stderr)
        return 1
    errors = problems(expected, actual)
    if errors:
        print("\n".join(errors), file=sys.stderr)
        return 1
    print(f"config example keys PASS: {len(expected)} top-level keys")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

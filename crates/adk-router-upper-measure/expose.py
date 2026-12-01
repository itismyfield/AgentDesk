"""Apply only the feature-gated exposure changes recorded by the measurement."""
from __future__ import annotations

from collections import defaultdict
import json
import re
import sys

from index import Index, cfg_attributes, crate_name
import prepare as p


PLAN = p.ROOT / "crates/adk-router-upper-measure/projection.json"
MACRO_NAME = "router_upper_measure_visibility"
FEATURE = b'feature = "test-support"'
VISIBILITY_MACRO = f'''
macro_rules! {MACRO_NAME} {{
    ([$($attribute:tt)*], $original:vis, $($item:tt)*) => {{
        #[cfg(feature = "test-support")]
        $($attribute)*
        pub $($item)*
        #[cfg(not(feature = "test-support"))]
        $($attribute)*
        $original $($item)*
    }};
}}
pub(crate) use {MACRO_NAME};
'''.encode()


def load_plan():
    if PLAN.exists():
        return json.loads(PLAN.read_text())
    return {"bindings": {}, "product_routes": [], "facade": [], "open": {}}


def save_plan(plan):
    PLAN.write_text(json.dumps(plan, indent=2, ensure_ascii=False, sort_keys=True) + "\n")


def index_declaration(index, record):
    module = index.module(record["crate"], tuple(record["module"]))
    index.scan(module)
    return index.decls[record["key"]]


def feature_test_cfg(attr):
    return re.sub(rb'\btest\b(?!-support|")', b'any(test, ' + FEATURE + b')', attr)


def gate_nodes(d):
    node = d.node
    while node is not None and node != d.module.body:
        for attr in cfg_attributes(node):
            if attr.startswith("#[cfg(") and not p.active([attr], False, True):
                previous = node.prev_named_sibling
                while previous and previous.type in {"line_comment", "block_comment", "attribute_item"}:
                    if previous.text.decode() == attr:
                        yield previous
                        break
                    previous = previous.prev_named_sibling
        node = node.parent


def normal_alternatives(d):
    for node, attrs in p.grouped(d.node.parent):
        if node == d.node or node.type != d.node.type or p.name_of(node) != d.name:
            continue
        if not p.active(attrs, True, True) and p.active(attrs, False, True):
            current = node.prev_named_sibling
            while current and current.type in {"attribute_item", "line_comment", "block_comment"}:
                if current.type == "attribute_item" and b"not(test)" in current.text:
                    yield current
                current = current.prev_named_sibling


def indent_of(src, n):
    line_start = src.rfind(b"\n", 0, n.start_byte) + 1
    return re.match(rb'[ \t]*', src[line_start:n.start_byte])[0]


def strip_visibility(code, visibility):
    if visibility:
        return code.removeprefix(visibility.encode()).lstrip()
    return code


def promote(d, original, indent):
    if d.kind == "mod_item" and d.node.child_by_field_name("body") is None:
        branch = b'#[cfg(not(' + FEATURE + b'))]\n' + indent + original
        attrs = [a.encode() for a in d.attrs if not a.startswith("#[allow")]
        if d.test_only:
            attrs = [feature_test_cfg(a) for a in attrs]
        other = b"\n".join(indent + a for a in attrs)
        if other:
            other += b"\n"
        return (
            branch + b"\n" + other + indent + b"#[cfg(" + FEATURE + b")]\n" +
            indent + b"pub " + strip_visibility(original, d.visibility)
        )
    if d.kind == "field":
        # The original trailing comma terminates the feature branch.
        repeat = [a.encode() for a in cfg_attributes(d.node) if not a.startswith("#[allow")]
        if d.test_only:
            repeat = [feature_test_cfg(a) for a in repeat]
        other = b''.join(indent + attr + b"\n" for attr in repeat)
        return (
            b'#[cfg(not(' + FEATURE + b'))]\n' + indent + original + b",\n" + other +
            indent + b"#[cfg(" + FEATURE + b")]\n" + indent + b"pub " +
            strip_visibility(original, d.visibility)
        )
    item = next(p.grouped(p.PARSER.parse(original).root_node))[0]
    attributes = original[:item.start_byte]
    if attributes:
        attributes = b"\n" + indent + attributes
    code = strip_visibility(original[item.start_byte:], d.visibility)
    return (
        b"crate::" + MACRO_NAME.encode() + b"! { [" + attributes +
        b"], " + d.visibility.encode() + b", " + code + b"\n" + indent + b"}"
    )


def item_start(d):
    node = d.node
    start = node.start_byte
    previous = node.prev_named_sibling
    while previous and previous.type in {"attribute_item", "line_comment", "block_comment"}:
        if previous.type == "attribute_item" or previous.text.startswith((b"///", b"/**")):
            start = previous.start_byte
        previous = previous.prev_named_sibling
    return start


def render(original, edits):
    def apply(start, end, ordered):
        out = []
        cursor = start
        while ordered and ordered[0][0] < end:
            lo, hi, callback = ordered.pop(0)
            if lo < cursor or hi > end:
                raise ValueError(f"overlapping edit {(lo, hi)} inside {(start, end)}")
            out.append(original[cursor:lo])
            content = apply(lo, hi, ordered)
            out.append(callback(content))
            cursor = hi
        out.append(original[cursor:end])
        return b"".join(out)
    ordered = sorted((lo, hi, func) for (lo, hi), func in edits.items())
    ordered.sort(key=lambda e: (e[0], -e[1]))
    return apply(0, len(original), ordered)


def apply_support_gates(index, edits, plan):
    for entry in plan.get("support_gates", []):
        file, line = entry["source"], entry["line"]
        source = index.source(file)
        lines = source.splitlines(keepends=True)
        offset = sum(map(len, lines[:line - 1]))
        text = lines[line - 1].rstrip(b"\r\n")
        stripped = text.lstrip()
        start = offset + len(text) - len(stripped)
        end = offset + len(text)
        if entry["action"] == "enable":
            assert stripped.startswith(b"#[cfg(") and b"test" in stripped, entry
            edits[file][start, end] = feature_test_cfg
        elif entry["action"] == "keep-test":
            assert re.match(rb"(?:pub(?:\([^)]*\))? )?mod \w+", stripped), entry
            indentation = source[offset:start]
            edits[file][start, start] = lambda _, pad=indentation: b"#[cfg(test)]\n" + pad
        else:
            raise ValueError(f"unknown support action {entry['action']}")


def promote_local_static(index, record, edits):
    module = index.module(record["crate"], tuple(record["module"]))
    pattern = re.compile(
        rb"(?m)^([ \t]*)(?:pub(?:\([^)]*\))? )?static " + re.escape(record["name"].encode()) + rb"\b"
    )
    matches = [node for node, _ in module.items()
               if node.type == "macro_invocation" and pattern.search(node.text)]
    assert len(matches) == 1, record
    node = matches[0]
    attr = node.prev_named_sibling
    assert attr.text == b"#[cfg(test)]", record
    file = record["source"]
    edits[file][attr.start_byte, attr.end_byte] = lambda _: b'#[cfg(all(test, not(' + FEATURE + b')))]'
    edits[file][node.start_byte, node.end_byte] = lambda invocation: (
        invocation + b'\n#[cfg(' + FEATURE + b')]\n' +
        pattern.sub(rb'\1pub static ' + record["name"].encode(), invocation, count=1)
    )


def apply_plan(plan, check=False):
    index = Index()
    edits = defaultdict(dict)
    macros = set()
    apply_support_gates(index, edits, plan)
    for record in plan["open"].values():
        if record["kind"] in {"thread_local", "task_local"}:
            promote_local_static(index, record, edits)
            continue
        d = index_declaration(index, record)
        src = index.source(d.file)
        if d.test_only:
            for attr in [*gate_nodes(d), *normal_alternatives(d)]:
                edits[d.file][attr.start_byte, attr.end_byte] = feature_test_cfg
        if d.visibility == "pub":
            continue
        use_macro = d.kind not in {"field", "mod_item"} or d.node.child_by_field_name("body") is not None
        if use_macro:
            macros.add(crate_name(d.module))
        indent = indent_of(src, d.node)
        start = item_start(d) if use_macro else d.node.start_byte
        edits[d.file][start, d.node.end_byte] = (
            lambda original, decl=d, pad=indent: promote(decl, original, pad)
        )

    rendered = {file: render(index.source(file), file_edits) for file, file_edits in edits.items()}

    facade = set(plan["facade"]) | {"services::discord", "services::observability", "services::tui_o"}
    assert "services" not in facade
    root_add = b'\n#[cfg(feature = "test-support")]\npub mod router_upper_measure {\n'
    root_add += b''.join(f"    pub use crate::{path};\n".encode() for path in sorted(facade))
    root_add += b"}\n"

    for crate in macros | {"agentdesk"}:
        file = index.roots[crate]
        rel = file.relative_to(p.ROOT).as_posix()
        initial = rendered[rel] if rel in edits else index.source(rel)
        addition = VISIBILITY_MACRO if crate in macros else b""
        if crate == "agentdesk":
            addition += root_add
        rendered[rel] = initial + addition

    if not check:
        for file, source in rendered.items():
            path = p.ROOT / file
            if path.read_bytes() != source:
                path.write_bytes(source)


if __name__ == "__main__":
    apply_plan(load_plan(), check="--check" in sys.argv)

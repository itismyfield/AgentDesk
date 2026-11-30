"""Resolve private-field diagnostics to visibility edits."""

from collections import defaultdict
import re

import vistool as vt


def message_target(code, message):
    names = [re.sub(r"<.*", "", name) for name in vt.NAME_IN_MSG.findall(message)]
    if code == "E0451" and message.startswith("fields "):
        if len(names) < 3 or re.search(r"\band \d+ other fields?\b", message):
            return (), ""
        *fields, owner = names
    elif len(names) >= 2:
        fields, owner = names[:1], names[1]
    else:
        return (), ""
    return tuple(field.rsplit("::", 1)[-1] for field in fields), owner


def _struct_at_path(widener, hits, module, side, lib):
    """Lower names its own modules directly. Upper prefixes lower modules with the lower crate name."""
    if side == "lower" and module:
        module = module[1:] if module[0] == "crate" else module
    elif side == "upper" and lib and module[:1] == [lib]:
        module = module[1:]
    else:
        return []
    return [(rel, i) for rel, i in hits if widener.layout.module_at(rel, i + 1) == tuple(module)]


def resolve_without_span(widener, fields, path, side, lib):
    *module, owner = path.split("::")
    hits = widener.unique_struct(owner)
    if len(fields) > 1:
        if module:
            hits = _struct_at_path(widener, hits, module, side, lib)
        hits = [(rel, i) for rel, i in hits if widener._place(rel, i + 1) is None]
    elif len(hits) > 1:
        hits = _struct_at_path(widener, hits, module, side, lib) or hits
    if len(hits) == 1:
        return _field_edits(widener, *hits[0], fields, owner)
    many = f"struct `{path}` defined {len(hits)} times in {widener.layout.crate}"
    candidates = [(rel, i) for rel, i in hits if all(
        field.isdigit() or vt.struct_body_field(widener.lines(rel), i, field) is not None for field in fields)]
    got = [_field_edits(widener, rel, i, fields, owner) for rel, i in candidates]
    edits = {key: op for batch, outcome in got if outcome == "edit" for key, op in batch.items()}
    return (edits, "edit") if edits else (got[0] if got else ({}, ("unresolved", many)))


def resolve_at_span(widener, rel, start, end, fields, path):
    owner = path.rsplit("::", 1)[-1]
    sline = vt.find_item_line(widener.lines(rel), start, end, owner, "item")
    if sline is None:
        return {}, ("unresolved", f"struct `{owner}` not at {rel}:{start + 1}")
    return _field_edits(widener, rel, sline, fields, owner)


def _field_edits(widener, rel, sline, fields, owner):
    if len(fields) == 1:
        return widener._field(rel, sline, fields[0], owner)
    grouped = defaultdict(list)
    for field in fields:
        edits, outcome = widener._field(rel, sline, field, owner)
        if outcome != "edit":
            return {}, ("unresolved", f"cannot widen field {owner}.{field} from {rel}:{sline + 1}")
        for key, op in edits.items():
            grouped[key].append(op)
    merged = {key: ops[0] if len(ops) == 1 else ("fields", tuple(ops)) for key, ops in grouped.items()}
    return merged, "edit"

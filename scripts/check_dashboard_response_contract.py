from __future__ import annotations

import argparse
import json
import re
from dataclasses import dataclass
from pathlib import Path

if __package__:
    from .rust_lex import COMMENT, LITERAL, blank_segments
else:
    from rust_lex import COMMENT, LITERAL, blank_segments

ROOT = Path(__file__).resolve().parent.parent
GENERATED = "dashboard/src/api/generated/dashboardResponses.ts"
SOURCES = (
    "src/server/routes/health_api/dashboard_response.rs",
    "src/services/discord/health/snapshot.rs",
    "src/services/discord/health/provider_probe.rs",
    "src/server/routes/agents_crud/dashboard_response.rs",
    "src/services/dashboard_response.rs",
    "src/services/dispatched_sessions/listing/dashboard_response.rs",
    "src/server/routes/campaigns/dashboard_response.rs",
    "src/db/campaigns.rs",
    "src/db/campaigns/deploy_checks.rs",
    "src/db/campaigns/issue_sync.rs",
    "src/db/campaigns/priority.rs",
    "src/db/campaigns/stale.rs",
)
CONTRACTS = (
    "PublicHealthResponse",
    "AgentListResponse",
    "SessionListResponse",
    "DispatchedSessionListResponse",
    "CampaignListResponse",
    "CampaignDigestListResponse",
    "CampaignDetailResponse",
)
ATTRIBUTE = r'#\[(?:[^\]"\n]|\n|"(?:\\.|[^"\\])*")*\]'
DECLARATION = re.compile(
    rf"(?m)^[ \t]*(?P<attrs>(?:{ATTRIBUTE}\s*)*)"
    r"(?:pub(?:\([^)]*\))?\s+)?(?P<kind>struct|enum)\s+(?P<name>\w+)"
    r"(?P<generics>\s*<(?:\s*'\w+\s*,?)+>)?\s*\{"
)
IDENTIFIER = r"(?:r#)?[A-Za-z_]\w*"
PASSIVE_SERDE = {"alias", "default", "deny_unknown_fields", "skip_deserializing"}


class ContractError(ValueError):
    pass


def delimited(source: str) -> list[str]:
    parts = []
    start = 0
    depth = []
    quoted = False
    escaped = False
    opening = dict(zip("({[<", ")}]>"))
    for index, char in enumerate(source):
        if quoted:
            if escaped:
                escaped = False
            elif char == "\\":
                escaped = True
            elif char == '"':
                quoted = False
            continue
        if char == '"':
            quoted = True
        elif char in opening:
            depth.append(opening[char])
        elif char in opening.values():
            if not depth or depth.pop() != char:
                raise ContractError(f"unbalanced declaration: {source}")
        elif not depth and char == ",":
            parts.append(source[start:index].strip())
            start = index + 1
    if depth or quoted:
        raise ContractError(f"unclosed declaration: {source}")
    if source[start:].strip():
        parts.append(source[start:].strip())
    return parts


def attributes(source: str) -> tuple[list[str], str]:
    found = []
    remaining = source.strip()
    while match := re.match(ATTRIBUTE, remaining):
        found.append(match[0][2:-1])
        remaining = remaining[match.end():].lstrip()
    return found, remaining


def serde_attributes(items: list[str], supported: set[str]) -> dict[str, str | None]:
    found = {}
    for item in items:
        if item.startswith(("cfg(", "cfg_attr(")):
            raise ContractError(f"conditional response field: {item}")
        if not (match := re.fullmatch(r"serde\((.*)\)", item, re.DOTALL)):
            continue
        for raw in delimited(match[1]):
            setting = re.fullmatch(r'(\w+)(?:\s*=\s*("(?:\\.|[^"\\])*"))?', raw)
            if not setting:
                raise ContractError(f"unsupported serde setting: {raw}")
            key = setting[1]
            if key in PASSIVE_SERDE:
                continue
            if key not in supported or key in found:
                raise ContractError(f"unsupported serde setting: {raw}")
            found[key] = json.loads(setting[2]) if setting[2] else None
    return found


def renamed(value: str, rule: str | None) -> str:
    if rule is None:
        return value
    if rule == "snake_case":
        return re.sub(r"(?<!^)(?=[A-Z])", "_", value).lower()
    if rule == "camelCase":
        parts = value.split("_")
        return parts[0][:1].lower() + parts[0][1:] + "".join(part.capitalize() for part in parts[1:])
    if rule == "lowercase":
        return value.lower()
    raise ContractError(f"unsupported serde rename_all: {rule}")


@dataclass
class Field:
    name: str
    rust: str
    modifiers: dict[str, str | None]


@dataclass
class Source:
    name: str
    kind: str
    path: str
    prefix: str
    contents: str


def serialized_rename_all(source: Source) -> str | None:
    attrs, _ = attributes(source.prefix)
    if not any(re.search(r"\bSerialize\b", attr) for attr in attrs if attr.startswith("derive(")):
        raise ContractError(f"{source.path}:{source.name} does not derive Serialize")
    return serde_attributes(attrs, {"rename_all", "rename"}).get("rename_all")


def read_sources(root: Path) -> dict[str, Source]:
    declarations = {}
    for path in SOURCES:
        clean, visible = blank_segments((root / path).read_text(), {COMMENT}, {COMMENT, LITERAL})
        borders = {}
        stack = []
        for brace in re.finditer(r"[{}]", visible):
            if brace[0] == "{":
                stack.append(brace.start())
            elif stack:
                borders[stack.pop()] = brace.start()
            else:
                raise ContractError(f"{path}: unmatched Rust closing brace")
        if stack:
            raise ContractError(f"{path}: unclosed Rust brace")
        for match in DECLARATION.finditer(clean):
            if visible[match.start("name"):match.end("name")] != match["name"]:
                continue
            source = Source(
                match["name"], match["kind"], path, match["attrs"],
                clean[match.end():borders[match.end() - 1]],
            )
            old = declarations.setdefault(source.name, source)
            if old is not source and "Serialize" in source.prefix and "Serialize" in old.prefix:
                raise ContractError(f"duplicate serializable responses: {old.path}:{old.name} and {path}:{source.name}")
            if "Serialize" in source.prefix and "Serialize" not in old.prefix:
                declarations[source.name] = source
    return declarations


def schema_name(name: str) -> str:
    return name[0].lower() + name[1:] + "Schema"


def type_parts(rust: str) -> tuple[str, list[str]]:
    name = re.sub(r"^&\s*(?:'\w+\s*)?(?:mut\s+)?", "", rust.strip())
    compact = re.sub(r"\s+", "", name)
    if compact.startswith("[") and compact.endswith("]"):
        return "Vec", [compact[1:-1]]
    if match := re.fullmatch(r"(\w+(?:::\w+)*)<(.*)>", compact):
        return match[1], [arg for arg in delimited(match[2]) if not re.fullmatch(r"'\w+", arg)]
    return compact, []


class Contract:
    def __init__(self, sources: dict[str, Source]):
        self.sources = sources
        self.emitted: dict[str, str] = {}
        self.visiting: set[str] = set()

    def schema(self, rust: str) -> str:
        path, args = type_parts(rust)
        name = path.rsplit("::", 1)[-1]
        if name == "()" and not args:
            return "z.null()"
        if name in {"String", "str", "Uuid", "DateTime"} and (not args or name == "DateTime"):
            return "z.string()"
        if name == "Value" and not args:
            return "z.json()"
        if re.fullmatch(r"(?:[iu](?:8|16|32|64|128|size)|f32|f64)", name) and not args:
            return "z.number()"
        if name == "bool" and not args:
            return "z.boolean()"
        if len(args) == 1:
            if name == "Option" or path == "priority::Field":
                return f"{self.schema(args[0])}.nullable()"
            if name in {"Vec", "BTreeSet", "HashSet"}:
                return f"z.array({self.schema(args[0])})"
        if name in {"BTreeMap", "HashMap"} and len(args) == 2:
            key, value = args
            if key in {"String", "str", "&str"}:
                return f"z.record(z.string(), {self.schema(value)})"
            key_source = self.sources.get(key.rsplit("::", 1)[-1])
            if key_source and key_source.kind == "enum":
                return f"z.partialRecord({self.schema(key)}, {self.schema(value)})"
        if not args and name in self.sources:
            self.emit(name)
            return schema_name(name)
        raise ContractError(f"unsupported response field type: {rust}")

    def fields(self, source: Source, rename_all: str | None) -> list[Field]:
        fields = []
        for part in delimited(source.contents):
            items, item = attributes(part)
            modifiers = serde_attributes(items, {"rename", "flatten", "skip", "skip_serializing", "skip_serializing_if"})
            if "skip" in modifiers or "skip_serializing" in modifiers:
                continue
            match = re.fullmatch(rf"(?:pub(?:\([^)]*\))?\s+)?({IDENTIFIER})\s*:\s*(.+)", item, re.DOTALL)
            if not match:
                raise ContractError(f"unsupported response field: {part}")
            key = modifiers.get("rename") or renamed(match[1].removeprefix("r#"), rename_all)
            fields.append(Field(key, match[2].strip(), modifiers))
        return fields

    def field_source(self, field: Field) -> str:
        name, args = type_parts(field.rust)
        if "flatten" in field.modifiers:
            optional = name == "Option" and len(args) == 1
            inner = args[0] if optional else field.rust
            declaration = self.sources.get(type_parts(inner)[0].rsplit("::", 1)[-1])
            if declaration is None or declaration.kind != "struct":
                raise ContractError(f"unsupported flatten: {field.rust}")
            if optional:
                return f"...{self.schema(inner)}.partial().shape"
            return f"...{self.schema(inner)}.shape"
        skip_if = field.modifiers.get("skip_serializing_if")
        if skip_if == "Option::is_none" and name == "Option" and len(args) == 1:
            schema = self.schema(args[0]) + ".optional()"
        elif skip_if == "Vec::is_empty" and name == "Vec":
            schema = self.schema(field.rust) + ".optional()"
        elif skip_if == "priority::Field::is_missing" and name == "priority::Field":
            schema = self.schema(field.rust) + ".optional()"
        elif skip_if is not None:
            raise ContractError(f"unsupported conditional serialization: {skip_if}")
        else:
            schema = self.schema(field.rust)
        return f"{json.dumps(field.name)}: {schema}"

    def enum(self, source: Source, rename_all: str | None) -> str:
        variants = []
        for part in delimited(source.contents):
            items, variant = attributes(part)
            attrs = serde_attributes(items, {"rename", "skip", "skip_serializing"})
            if "skip" in attrs or "skip_serializing" in attrs:
                continue
            if not re.fullmatch(IDENTIFIER, variant):
                raise ContractError(f"non-unit response enum: {part}")
            variants.append(attrs.get("rename") or renamed(variant, rename_all))
        if not variants:
            raise ContractError(f"empty enum {source.name}")
        return f"z.enum({json.dumps(variants)})"

    def emit(self, name: str) -> None:
        if name in self.emitted:
            return
        if name in self.visiting:
            raise ContractError(f"recursive response: {name}")
        source = self.sources.get(name)
        if source is None:
            raise ContractError(f"missing response declaration {name}")
        self.visiting.add(name)
        rename_all = serialized_rename_all(source)
        try:
            if source.kind == "enum":
                value = self.enum(source, rename_all)
            else:
                fields = [self.field_source(field) for field in self.fields(source, rename_all)]
                value = "z.looseObject({\n" + "".join(f"  {field},\n" for field in fields) + "})"
        except ContractError as error:
            raise ContractError(f"{source.path}:{name}: {error}") from error
        schema = schema_name(name)
        self.emitted[name] = (
            f"export const {schema} = {value};\n"
            f"export type {name} = z.infer<typeof {schema}>;\n"
        )
        self.visiting.remove(name)


def summary_projection(root: Path, contract: Contract) -> str:
    source, = blank_segments((root / "src/server/routes/campaigns.rs").read_text(), {COMMENT})
    match = re.search(r'const SUMMARY_OMITTED_NODE_FIELDS: \[&str; (\d+)\]\s*=\s*\[(.*?)\];', source, re.DOTALL)
    if not match:
        raise ContractError("missing Rust campaign summary projection")
    fields = [json.loads(part) for part in delimited(match[2])]
    node_input = contract.sources["NodeInput"]
    defined = {field.name for field in contract.fields(node_input, serialized_rename_all(node_input))}
    if len(fields) != int(match[1]) or len(set(fields)) != len(fields) or not set(fields) <= defined:
        raise ContractError(f"unrecognized Rust campaign summary projection: {fields}")
    mask = ", ".join(f"{json.dumps(field)}: true" for field in fields)
    return f"""export const campaignSummaryNodeSchema = nodeSchema.partial({{ {mask} }});
export const campaignSummarySchema = campaignSchema.extend({{
  nodes: z.array(campaignSummaryNodeSchema),
  nodes_partial: z.literal(true),
}});
export const campaignSummaryListResponseSchema = campaignListResponseSchema.extend({{
  campaigns: z.array(campaignSummarySchema),
}});
"""


def detail_projection(contract: Contract) -> str:
    def selected(name: str, keys: tuple[str, ...]) -> list[Field]:
        source = contract.sources.get(name)
        if source is None:
            raise ContractError(f"missing health projection {name}")
        fields = {field.name: field for field in contract.fields(source, serialized_rename_all(source))}
        missed = set(keys) - fields.keys()
        if missed:
            raise ContractError(f"{source.path}:{name} no longer has dashboard fields: {sorted(missed)}")
        return [fields[key] for key in keys]

    provider = selected(
        "ProviderHealthSnapshot",
        ("name", "connected", "active_turns", "queue_depth", "sessions", "restart_pending", "last_turn_at"),
    )
    standalone_omits = ("uptime_secs", "global_active", "global_finalizing")
    *detail, providers = selected(
        "DiscordHealthSnapshot",
        ("status", "version", "deferred_hooks", "queue_depth", "watcher_count",
         "recovery_duration", "degraded_reasons", *standalone_omits, "providers"),
    )
    if (re.sub(r"\s+", "", providers.rust) != "Vec<ProviderHealthSnapshot>"
            or providers.modifiers.keys() - {"rename"}):
        raise ContractError("DiscordHealthSnapshot.providers must serialize a Vec<ProviderHealthSnapshot> without skipping or flattening")
    detail += selected("PublicHealthSummary", ("db", "dashboard"))
    detail += selected("PublicHealthResponse", ("startup_degraded_reasons",))
    provider_fields = "".join(f"  {contract.field_source(field)},\n" for field in provider)
    detail_fields = "".join(
        f"  {contract.field_source(field)}{'.optional()' if field.name in standalone_omits else ''},\n"
        for field in detail
    )
    providers_field = f"{json.dumps(providers.name)}: z.array(dashboardHealthProviderSchema).optional()"
    return (
        "export const dashboardHealthProviderSchema = z.looseObject({\n"
        f"{provider_fields}}});\n"
        "export const dashboardHealthDetailSchema = z.looseObject({\n"
        f"{detail_fields}  {providers_field},\n}});\n"
    )


def generate(root: Path) -> str:
    contract = Contract(read_sources(root))
    for name in CONTRACTS:
        contract.emit(name)
    detail = detail_projection(contract)
    schemas = "\n".join(contract.emitted.values())
    return 'import { z } from "zod";\n\n' + schemas + "\n" + summary_projection(root, contract) + "\n" + detail


def main() -> int:
    parser = argparse.ArgumentParser(description="Keep dashboard Zod response contracts in sync with Rust Serialize DTOs")
    parser.add_argument("--write", action="store_true")
    args = parser.parse_args()
    destination = ROOT / GENERATED
    try:
        expected = generate(ROOT)
    except (ContractError, OSError, json.JSONDecodeError) as error:
        parser.exit(1, f"{error}\n")
    if args.write:
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_text(expected)
        return 0
    if not destination.exists() or destination.read_text() != expected:
        parser.exit(1, f"{GENERATED} disagrees with the Rust response DTOs; generate it with python3 scripts/check_dashboard_response_contract.py --write and review the API change\n")
    print("dashboard response contracts match their Rust DTOs")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

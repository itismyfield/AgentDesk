from dataclasses import dataclass
import json
import os
from pathlib import Path
import re

SURFACES = ("system_prompt", "runtime_guide", "skill")
REQUIRED_FIELDS = {
    "id", "surface", "input", "user_correction", "must_follow", "must_avoid", "tags",
}
PORTABLE_ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,79}")
PORTABLE_PART = re.compile(r"[A-Za-z0-9_.-]+")
MAX_RECORD_BYTES = 1024 * 1024


class EvalError(Exception):
    pass


@dataclass(frozen=True, slots=True)
class Case:
    row: int
    case_id: str
    surface: str
    input_text: str
    user_correction: str
    must_follow: tuple[str, ...]
    must_avoid: tuple[str, ...]
    tags: tuple[str, ...]
    prompt_path: str


def utf8_text(value: object) -> bool:
    if not isinstance(value, str) or not value.strip():
        return False
    try:
        value.encode("utf-8")
    except UnicodeError:
        return False
    return True


def parse_case(value: object, row: int) -> Case:
    def invalid(reason: str) -> EvalError:
        return EvalError(f"dataset row {row}: {reason}")

    if not isinstance(value, dict):
        raise invalid("expected a JSON object")
    missing = REQUIRED_FIELDS - value.keys()
    if missing:
        raise invalid(f"missing required fields: {', '.join(sorted(missing))}")
    if value.keys() - (REQUIRED_FIELDS | {"prompt_path"}):
        raise invalid("unknown field; see case.schema.json")
    for field in ("id", "surface", "input", "user_correction"):
        if not utf8_text(value[field]):
            raise invalid(f"{field} must be nonblank UTF-8 text")
    if not PORTABLE_ID.fullmatch(value["id"]):
        raise invalid("id must match the portable identifier format")
    if value["surface"] not in SURFACES:
        raise invalid("surface must be system_prompt, runtime_guide or skill")

    def strings(field: str) -> tuple[str, ...]:
        items = value[field]
        if not isinstance(items, list) or not all(utf8_text(item) for item in items):
            raise invalid(f"{field} must be an array of nonblank UTF-8 strings")
        if len(items) != len(set(items)):
            raise invalid(f"{field} must not contain duplicate strings")
        return tuple(items)

    must_follow, must_avoid, tags = (strings(field) for field in ("must_follow", "must_avoid", "tags"))
    if not (must_follow or must_avoid):
        raise invalid("at least one must_follow or must_avoid criterion is required")

    prompt_path = value.get("prompt_path", f'{value["surface"]}.md')
    if not isinstance(prompt_path, str) or not all(
        PORTABLE_PART.fullmatch(part) and part not in {".", ".."}
        for part in prompt_path.split("/")
    ):
        raise invalid("prompt_path must contain only portable relative path components")
    return Case(row, value["id"], value["surface"], value["input"], value["user_correction"],
                must_follow, must_avoid, tags, prompt_path)


def unique_fields(pairs: list[tuple[str, object]]) -> dict[str, object]:
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate JSON key")
        result[key] = value
    return result


def reject_json_constant(constant: str) -> None:
    raise ValueError("nonstandard JSON constant")


def inside_checkout(path: Path, repository: Path) -> bool:
    return path.is_relative_to(repository) or any(
        parent.is_dir() and parent.samefile(repository) for parent in path.parents
    )


def dataset_path(filename: str | Path, repository: Path) -> Path:
    try:
        repository = repository.resolve(strict=True)
        path = Path(filename).expanduser()
        if inside_checkout(Path(os.path.abspath(path)), repository):
            raise EvalError("dataset must be outside the repository")
        path = path.resolve(strict=True)
        if inside_checkout(path, repository):
            raise EvalError("dataset must be outside the repository")
        if not path.is_file():
            raise EvalError("dataset must be a regular JSONL file")
        return path
    except FileNotFoundError:
        raise EvalError("dataset file not found; provide an external JSONL file") from None
    except (OSError, RuntimeError, ValueError):
        raise EvalError("cannot resolve external dataset file") from None


def load_dataset(filename: str | Path, repository: Path) -> list[Case]:
    path = dataset_path(filename, repository)
    cases, seen = [], set()
    try:
        with path.open("rb") as stream:
            for row, line in enumerate(iter(lambda: stream.readline(MAX_RECORD_BYTES + 1), b""), 1):
                if len(line) > MAX_RECORD_BYTES:
                    raise EvalError(f"dataset row {row}: record exceeds 1 MiB")
                try:
                    value = json.loads(line.decode("utf-8"), object_pairs_hook=unique_fields,
                                       parse_constant=reject_json_constant)
                except (ValueError, RecursionError):
                    raise EvalError(f"dataset row {row}: expected valid UTF-8 JSON without duplicate keys") from None
                case = parse_case(value, row)
                if case.case_id in seen:
                    raise EvalError(f"dataset row {row}: duplicate id")
                seen.add(case.case_id)
                cases.append(case)
    except OSError:
        raise EvalError("cannot read external dataset file") from None
    if not cases:
        raise EvalError("dataset is empty; provide at least one JSONL record")
    return cases

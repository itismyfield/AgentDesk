import base64
import hashlib
import re

if __package__:
    from .dataset import EvalError
else:
    from dataset import EvalError

SLOTS = {
    "prompts/agentdesk-runtime-guide.md": "agentdesk_runtime_guide",
    "prompts/tool-output-efficiency.md": "tool_output_efficiency",
}
SHA = re.compile(r"[0-9a-f]{40}")
SKILL_SCOPE = re.compile(r"skills/([A-Za-z0-9_-][A-Za-z0-9_.-]*)/.+")
SKILL = re.compile(r"skills/[A-Za-z0-9_-][A-Za-z0-9_.-]*/SKILL\.md")
MAX_TEXT_BYTES = 1024 * 1024


def changes(files):
    result, projected = {}, set()

    def add(path, before, after):
        if not path.startswith(("prompts/", "skills/")):
            return
        if path not in SLOTS and not SKILL.fullmatch(path):
            match = SKILL_SCOPE.fullmatch(path)
            if not match:
                raise EvalError("unsupported changed prompt or skill path")
            projected.add(f"skills/{match[1]}/SKILL.md")
            return
        if path in result:
            raise EvalError("conflicting prompt changes")
        result[path] = before, after

    for item in files:
        path = item["filename"]
        status = item["status"]
        if status == "renamed":
            add(item["previous_filename"], True, False)
            add(path, False, True)
        elif path.startswith(("prompts/", "skills/")):
            sides = {"added": (False, True), "copied": (False, True),
                     "removed": (True, False), "modified": (True, True),
                     "changed": (True, True)}
            if status not in sides:
                raise EvalError("unsupported changed prompt or skill status")
            add(path, *sides[status])
    for path in projected:
        result.setdefault(path, (None, None))
    return result


def tree_entry(api, repository, root, path, cache):
    parent = root
    parts = path.split("/")
    for depth, part in enumerate(parts):
        if not SHA.fullmatch(parent):
            raise EvalError("invalid SHA in pinned Git tree")
        if parent not in cache:
            response = api(f"{repository}/git/trees/{parent}")
            if response["sha"] != parent or response["truncated"] is not False:
                raise EvalError("cannot verify pinned Git tree")
            entries = {}
            for item in response["tree"]:
                name = item["path"]
                if "/" in name or name in entries:
                    raise EvalError("invalid non-recursive Git tree entries")
                entries[name] = item
            cache[parent] = entries
        entry = cache[parent].get(part)
        if entry is None or depth == len(parts) - 1:
            return entry
        if entry["type"] != "tree" or entry["mode"] != "040000":
            raise EvalError("changed prompt path crosses a non-directory Git entry")
        parent = entry["sha"]
    raise EvalError("invalid changed prompt path")


def read_side(api, repository, commit, paths, side):
    response = api(f"{repository}/git/commits/{commit}")
    if response["sha"] != commit:
        raise EvalError("cannot verify pinned Git commit")
    root = response["tree"]["sha"]
    cache = {}
    entries = {path: tree_entry(api, repository, root, path, cache) for path in paths}
    content = {}
    for path, expected in paths.items():
        entry = entries[path]
        if expected[side] is not None and (entry is not None) != expected[side]:
            raise EvalError("changed file does not match pinned commit tree")
        if entry is None:
            content[path] = None
            continue
        sha = entry["sha"]
        if entry["type"] != "blob" or entry["mode"] not in {"100644", "100755"} or not SHA.fullmatch(sha):
            raise EvalError("changed prompt is not a regular Git blob")
        if entry.get("size", 0) > MAX_TEXT_BYTES:
            raise EvalError("changed prompt is too large")
        blob = api(f"{repository}/git/blobs/{sha}")
        if blob["encoding"] != "base64" or blob["sha"] != sha:
            raise EvalError("invalid Git blob response")
        raw = base64.b64decode("".join(blob["content"].splitlines()), validate=True)
        if len(raw) > MAX_TEXT_BYTES:
            raise EvalError("changed prompt is too large")
        prefix = f"blob {len(raw)}\0".encode("ascii")
        if hashlib.sha1(prefix + raw, usedforsecurity=False).hexdigest() != sha:
            raise EvalError("changed prompt blob failed integrity check")
        text = raw.decode("utf-8")
        if not text.strip() or "\0" in text:
            raise EvalError("changed prompt is not nonblank UTF-8 text")
        content[path] = text
    return content


def assemble(audit, changes_by_path):
    if audit["origin"] not in {"current_session", "latest_saved"} or not audit["sections"]:
        raise EvalError("no captured prompt available for the evaluation agent")
    replacements = {SLOTS[path]: text for path, text in changes_by_path.items() if path in SLOTS}
    parts, seen = [], set()
    for item in audit["sections"]:
        name, text = item["name"], item["text"]
        if not isinstance(text, str) or not text.strip():
            raise EvalError("invalid section in captured prompt")
        if name in replacements:
            if name in seen:
                raise EvalError("duplicate changed section in captured prompt")
            seen.add(name)
            text = replacements[name]
            if name == "agentdesk_runtime_guide" and text is not None:
                text = "[AgentDesk Runtime Guide]\n" + text
        if text is not None:
            parts.append(text)
    if seen != replacements.keys():
        raise EvalError("changed section missing from captured prompt")
    for path, text in sorted(changes_by_path.items()):
        if SKILL.fullmatch(path) and text is not None:
            parts.append(f"[Skill: {path}]\n{text}")
    output = ""
    for part in parts:
        if output and not output[-1].isspace() and not part[0].isspace():
            output += "\n\n"
        output += part
    if not output.strip():
        raise EvalError("assembled prompt is empty")
    return output

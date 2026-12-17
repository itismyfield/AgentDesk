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


class PullRequestError(EvalError):
    pass


def changes(files):
    result, projected = {}, {}
    sides = {"added": (False, True), "copied": (False, True), "removed": (True, False),
             "modified": (True, True), "changed": (True, True)}

    def add(path, status):
        if path == "skills/manifest.json" or not path.startswith(("prompts/", "skills/")):
            return
        if status not in sides:
            raise PullRequestError("unsupported changed prompt or skill status")
        if path not in SLOTS and not SKILL.fullmatch(path):
            match = SKILL_SCOPE.fullmatch(path)
            if not match:
                raise PullRequestError("unsupported changed prompt or skill path")
            projected[f"skills/{match[1]}/SKILL.md"] = (None, None)
            return
        if path in result:
            raise PullRequestError("conflicting prompt changes")
        result[path] = sides[status]

    for item in files:
        status = item["status"]
        if status == "renamed":
            add(item["previous_filename"], "removed")
            status = "added"
        add(item["filename"], status)
    return projected | result


def tree_entry(api, repository, parent, path, cache):
    parts = path.split("/")
    for depth, part in enumerate(parts):
        if not SHA.fullmatch(parent):
            raise PullRequestError("invalid SHA in pinned Git tree")
        if parent not in cache:
            response = api(f"{repository}/git/trees/{parent}")
            if response["sha"] != parent or response["truncated"] is not False:
                raise PullRequestError("cannot verify pinned Git tree")
            entries = {}
            for item in response["tree"]:
                name = item["path"]
                if "/" in name or name in entries:
                    raise PullRequestError("invalid non-recursive Git tree entries")
                entries[name] = item
            cache[parent] = entries
        entry = cache[parent].get(part)
        if entry is None or depth == len(parts) - 1:
            return entry
        if entry["type"] != "tree" or entry["mode"] != "040000":
            raise PullRequestError("changed prompt path crosses a non-directory Git entry")
        parent = entry["sha"]
    raise PullRequestError("invalid changed prompt path")


def read_side(api, repository, commit, paths, side):
    response = api(f"{repository}/git/commits/{commit}")
    if response["sha"] != commit:
        raise PullRequestError("cannot verify pinned Git commit")
    cache, content = {}, {}
    for path, expected in paths.items():
        entry = tree_entry(api, repository, response["tree"]["sha"], path, cache)
        if expected[side] is not None and (entry is not None) != expected[side]:
            raise PullRequestError("changed file does not match pinned commit tree")
        if entry is None:
            content[path] = None
            continue
        sha = entry["sha"]
        if entry["type"] != "blob" or entry["mode"] not in {"100644", "100755"} or not SHA.fullmatch(sha):
            raise PullRequestError("changed prompt is not a regular Git blob")
        if entry.get("size", 0) > MAX_TEXT_BYTES:
            raise PullRequestError("changed prompt is too large")
        blob = api(f"{repository}/git/blobs/{sha}")
        if blob["encoding"] != "base64" or blob["sha"] != sha:
            raise PullRequestError("invalid Git blob response")
        try:
            raw = base64.b64decode("".join(blob["content"].splitlines()), validate=True)
            text = raw.decode("utf-8")
        except ValueError:
            raise PullRequestError("invalid prompt blob encoding") from None
        if len(raw) > MAX_TEXT_BYTES:
            raise PullRequestError("changed prompt is too large")
        prefix = f"blob {len(raw)}\0".encode("ascii")
        if hashlib.sha1(prefix + raw, usedforsecurity=False).hexdigest() != sha:
            raise PullRequestError("changed prompt blob failed integrity check")
        if not text.strip() or "\0" in text:
            raise PullRequestError("changed prompt is not nonblank UTF-8 text")
        content[path] = text
    return content


def assemble(audit, changes_by_path):
    if audit["origin"] not in {"current_session", "latest_saved"} or not audit["sections"]:
        raise PullRequestError("no captured prompt available for the evaluation agent")
    replacements = {SLOTS[path]: text for path, text in changes_by_path.items() if path in SLOTS}
    parts, seen = [], set()
    for item in audit["sections"]:
        name, text = item["name"], item["text"]
        if not isinstance(text, str) or not text.strip():
            raise PullRequestError("invalid section in captured prompt")
        if name in replacements:
            if name in seen:
                raise PullRequestError("duplicate changed section in captured prompt")
            seen.add(name)
            text = replacements[name]
            if name == "agentdesk_runtime_guide" and text is not None:
                text = "[AgentDesk Runtime Guide]\n" + text
        if text is not None:
            parts.append(text)
    if seen != replacements.keys():
        raise PullRequestError("changed section missing from captured prompt")
    for path, text in sorted(changes_by_path.items()):
        if SKILL.fullmatch(path) and text is not None:
            parts.append(f"[Skill: {path}]\n{text}")
    output = ""
    for part in parts:
        if output and not output[-1].isspace() and not part[0].isspace():
            output += "\n\n"
        output += part
    if not output.strip():
        raise PullRequestError("assembled prompt is empty")
    return output

"""The narrow PR CI exception for edits to the runtime-loaded guide."""

from rust_include_reads import git_bytes

RUNTIME_GUIDE = "prompts/agentdesk-runtime-guide.md"
GUIDE_LOADER = "src/services/discord/prompt_builder/runtime_guide.rs"


def guide_content_edit(root: str, base: str, head: str, entries: list[tuple[str, str, str]]) -> bool:
    if entries != [("M", RUNTIME_GUIDE, RUNTIME_GUIDE)]:
        return False
    diff = git_bytes(root, "diff", "--raw", "--no-abbrev", "-z", base, head, "--", RUNTIME_GUIDE)
    old_mode, new_mode, old_blob, new_blob, _status = diff.split(b"\0", 1)[0].split()
    if old_mode[1:] != new_mode or old_blob == new_blob:
        return False
    git_bytes(root, "show", f"{head}:{RUNTIME_GUIDE}").decode("utf-8")
    return True


def guide_scan_source(path: str, text: str) -> str:
    if path == GUIDE_LOADER:
        declaration = f'const GUIDE_PATH: &str = "{RUNTIME_GUIDE}";'
        uses = (declaration, "=> root.join(GUIDE_PATH),")
        if (text.count("GUIDE_PATH") == len(uses) and all(use in text for use in uses)
                and "read_profile_prompt(&path," in text):
            return text.replace(declaration, "", 1)
    return text

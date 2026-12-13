#!/usr/bin/env python3
"""Check portable paths in deployable files and private values in public skills."""

from __future__ import annotations

import argparse
import ipaddress
import os
import re
import subprocess
import sys
from pathlib import Path

from generate_env_reference import ParseError, blank_test_modules


USER_HOME = re.compile(r"(?:file://|(?<![\w./-]))(?:/(?:Users|home)/|/?[A-Z]:[\\/]+Users[\\/]+)([a-z0-9][a-z0-9._-]*)", re.I)
HOME_EXAMPLES = frozenset(("replace_me", "user", "me", "example"))
HOST_ALIAS = re.compile(r"(?<![\w-])(?:mac-?(?:book(?:-pro)?|mini)|win-(?:desktop|wsl)|wcjy-home[0-9]+)(?:-[a-z0-9_]+)*(?![\w-])", re.I)
HOST_CONTEXT = re.compile(r"(?:https?://|ssh://|postgres(?:ql)?://|\bssh\s|\bscp\s|\b(?:host(?:name)?|node(?:_id)?|instance_id|peer|target|endpoint)(?:[\w-]*)(?:[\s\"]*)[:=]|\$\{[A-Za-z0-9_]+:-)", re.I)
NETWORK_HOST = re.compile(r"(?:https?|ssh|postgres(?:ql)?)://(?:[^/\s\"'@]{1,250}@)?(?P<host>\[[0-9a-f:.]+\]|[a-z0-9.-]{1,253})|(?<![a-z0-9.-])(?P<default>(?:[0-9]{1,3}\.){3}[0-9]{1,3}|[a-z0-9.-]{1,240}\.(?:ts\.net|local))(?=[:\s\"'}/]|$)", re.I)
NETWORK_DEFAULT = re.compile(r"\b(?:PGHOST|PG_TUNNEL_(?:HOST|SSH_TARGET)|[A-Za-z0-9_]*(?:_HOST|_URL|_ENDPOINT|_ORIGIN|_PEER|_NODE|_SSH_TARGET))\s*=|\$\{[A-Za-z0-9_]+:-", re.I)
PRIVATE_NETS = tuple(ipaddress.ip_network(value) for value in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "100.64.0.0/10", "fc00::/7"))
VAULT_LAYOUT = re.compile(r"\b(?:Obsidian|Remote)Vault\b", re.I)
VAULT_FALLBACK = re.compile(r"\$HOME|~/|Path\.home|\bhome\.join|\.join\(|\$\{[^}]*:-|os\.getenv|=\s*[\"']", re.I)
PRIVATE_SIGNING = re.compile(r"\bcom\.itismyfield\.agentdesk\b|Developer ID Application:\s*[A-Za-z][^\n\"]+\s+\([A-Z0-9]{10}\)", re.I)
PRIVATE_REPO = re.compile(r"(?<![\w.-])itismyfield/(?!AgentDesk(?:\.git)?(?![\w.-]))[\w.-]+", re.I)
REPO_DEFAULT = re.compile(r"--repo\b|github\.com|(?:repo|repository).{0,25}(?:=|:)|\$\{[^}]*:-", re.I)
PERSONAL_ROLE = re.compile(r"[\"'](?:project-agentdesk|agent:project-agentdesk|adk-dashboard|token-manager|ch-td|obujang|yohoejang)[\"']", re.I)
ROLE_DEFAULT = re.compile(r"\bfallback|\bdefault|\bconst\b|\b(?:ASSIGNEE|AGENT_ID|agent_id|role|owner|source)\s*[=:]|--(?:arg source|assignee|label)\b", re.I)
PIN_LEDGER = re.compile(r"scripts/test_only_module_skip_pin\.d/(?:mac-book-7353|mac-mini-(?:6871|7272|7339|7353|8127|8464)|win-wsl-8705)-[a-z0-9_]+\.txt")
SELECTED_TREES = frozenset(("src", "crates", "scripts", "dashboard", "policies", "routines"))
SELECTED_FILES = frozenset(("agentdesk.example.yaml", "Makefile"))

# Report the rule, never the matched value. Operator-specific literals belong in a local list.
SKILL_RULES = (
    ("private-path", r"/(?:Users|home)/[\w.-]+|[A-Z]:[\\/]Users[\\/]\w"
     r"|\b(?:Obsidian|Remote)[_-]?Vault\b"),
    # RFC 1918 and the Tailscale range (100.64.0.0/10); loopback stays allowed.
    ("private-ip", r"(?<![\d.])(?:10(?:\.\d{1,3}){3}|172\.(?:1[6-9]|2\d|3[01])(?:\.\d{1,3}){2}"
     r"|192\.168(?:\.\d{1,3}){2}|100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7])(?:\.\d{1,3}){2})(?!\.?\d)"),
    ("nickname", r"(?<![가-힣])[가-힣](?:부장|회장)(?![가-힣])"),
    ("host", r"(?<![\w-])(?:mac-?(?:book|mini)|win-(?:desktop|wsl))(?:-[\w-]+)?(?![\w-])"
     r"|\b[\w.-]+\.(?:ts\.net|local)\b"),
    ("email", r"[\w.+-]+@[\w.-]+\.[A-Z]{2,}\b"),
    ("discord-id", r"(?<![0-9])[0-9]{17,20}(?![0-9])"),
    ("vault-item", r"\bop://|\bop\s+item\s+get\s+[\"']?[\w-]"
     r"|1Password[^\n]{0,40}(?:항목|item)\s*[:=]\s*[\"']?[\w-]"),
    ("literal-credential", r"\b(?:gh[pousr]_|github_pat_|sk-)[A-Za-z0-9_-]{16,}\b"
     r"|\b(?:tskey-[A-Za-z0-9_-]{10,}|(?:AIza|mfa\.)[A-Za-z0-9_-]{30,})\b"
     r"|\b[A-Za-z0-9_-]{20,}\.[A-Za-z0-9_-]{6}\.[A-Za-z0-9_-]{20,}\b"
     r"|\bBearer[ \t]+[A-Za-z0-9._~+/-]{16,}"
     r"|(?<![A-Za-z0-9])(?:token|api[_ -]?key|secret)[\"']?\s*[:=]\s*[\"']?[A-Za-z0-9._~+/-]{16,}"),
)
SKILL_PATTERNS = tuple((label, re.compile(pattern, re.IGNORECASE)) for label, pattern in SKILL_RULES)

def tracked_paths(root: Path) -> list[Path]:
    top = subprocess.check_output(["git", "-C", str(root), "rev-parse", "--show-toplevel"], stderr=subprocess.DEVNULL)
    if Path(top.decode("utf-8").strip()).resolve() != root:
        raise ValueError("portable defaults require a checkout root")
    names = subprocess.check_output(["git", "-C", str(root), "ls-files", "--cached", "-z"], stderr=subprocess.DEVNULL)
    paths = (Path(name) for name in names.decode("utf-8", errors="surrogateescape").split("\0") if name)
    return sorted({path for path in paths if path.parts[0] in SELECTED_TREES or path.as_posix() in SELECTED_FILES})


def private_address(host: str) -> bool:
    try:
        address = ipaddress.ip_address(host.strip("[]"))
    except ValueError:
        return host.lower().endswith((".ts.net", ".local"))
    return any(address in net for net in PRIVATE_NETS)


RELEASE_CATALOG_ID = "https://agentdesk.local/a2ui/catalogs/release-notes/v1/catalog.json"
CATALOG_REFERENCES = {
    "dashboard/src/components/release-notes/releaseNotesCatalog.tsx": "export const RELEASE_NOTES_CATALOG_ID =",
    "dashboard/src/components/release-notes/ReleaseNoteSurface.test.tsx": '{ version: "1.0", createSurface: { surfaceId: SURFACE, catalogId:',
    "scripts/check-portable-paths.py": "RELEASE_CATALOG_ID =",
}
LEGACY_LAYOUT_PATH = "scripts/portable-operator-migration-dry-run.py"
LEGACY_LAYOUT_LINE = 'previous = args.obsidian_vault_root / "RemoteVault"'
VAULT_FIXTURE_LINE = 'let remote = root.join("ObsidianVault").join("RemoteVault");'
FIXTURE_REPO = "itismyfield/cookingheart"


def portable_rules(path: str, line: str) -> set[str]:
    hits = set()
    lower = line.lower()
    if ("/users/" in lower or "/home/" in lower or "\\users" in lower) and not (
        lower.lstrip().startswith(("///", "//!")) and "/api/home/" in lower
        or path == "src/server/routes/domains/admin.rs" and line.strip().startswith('.route("/' + "home/kpi-trends" + '",')
    ):
        if any(match[1].lower() not in HOME_EXAMPLES for match in USER_HOME.finditer(line)):
            hits.add("private-home")
    if any(word in lower for word in ("mac", "win-", "wcjy")) and HOST_ALIAS.search(line) and (HOST_CONTEXT.search(line) or NETWORK_DEFAULT.search(line)):
        hits.add("private-host")
    if "vault" in lower and VAULT_LAYOUT.search(line) and VAULT_FALLBACK.search(line):
        if (path, line.strip()) != (LEGACY_LAYOUT_PATH, LEGACY_LAYOUT_LINE) and not (
            path == "scripts/check-portable-paths.py" and line.startswith(("LEGACY_LAYOUT_LINE =", "VAULT_FIXTURE_LINE ="))
        ):
            hits.add("private-vault-fallback")
    catalog = CATALOG_REFERENCES.get(path)
    network_line = line
    if catalog and line.strip().startswith(catalog):
        network_line = line.replace(f'"{RELEASE_CATALOG_ID}"', '""')
    default = NETWORK_DEFAULT.search(network_line) is not None
    if "://" in network_line or default:
        if any(private_address(match["host"] or match["default"])
               for match in NETWORK_HOST.finditer(network_line)
               if match["host"] or default):
            hits.add("private-network-default")
    if "itismyfield/" in lower and PRIVATE_REPO.search(line) and REPO_DEFAULT.search(line):
        repo_provenance = (
            path.startswith("dashboard/src/kit/")
            and (line.lstrip().startswith("//") or path == "dashboard/src/kit/README.md")
            and all(match[0] == "itismyfield/agentdesk-ui-kit" for match in PRIVATE_REPO.finditer(line))
        )
        if not repo_provenance and not (path == "scripts/check-portable-paths.py" and line == f'FIXTURE_REPO = "{FIXTURE_REPO}"'):
            hits.add("private-repo-default")
    if ("developer id" in lower or "com.itismyfield" in lower) and PRIVATE_SIGNING.search(line):
        hits.add("private-signing")
    if PERSONAL_ROLE.search(line) and ROLE_DEFAULT.search(line):
        hits.add("private-role-default")
    return hits


def path_rules(path: str) -> set[str]:
    hits = set()
    if HOST_ALIAS.search(path) and not PIN_LEDGER.fullmatch(path):
        hits.add("private-host")
    if VAULT_LAYOUT.search(path):
        hits.add("private-vault-fallback")
    if USER_HOME.search(path) or re.search(r"(?<![a-z0-9])(?:itismyfield|obujang|yohoejang)(?![a-z0-9])", path, re.I):
        hits.add("private-home")
    return hits


FIXTURE_HOME_NAMES = frozenset(("alice", "config.toml", "elsewhere", "fake", "fakeuser", "operator", "private", "remote", "space_head", "u", "x", "xdg"))
FIXTURE_HOST_NAMES = frozenset(("mac-book", "mac-book-endpoint", "mac-book-release", "mac-mini", "mac-mini-endpoint", "mac-mini-release", "macbook"))
FIXTURE_NETWORK_HOSTS = frozenset((
    "10.0.0.5", "100.64.0.1", "100.64.0.5", "100.64.0.7", "100.64.0.9", "100.64.0.11",
    "192.168.0.1", "192.168.1.20", "192.168.1.99",
    "mac-book.local", "mac-mini.tail1234.ts.net", "mac-mini.tail9999.ts.net",
    "node-a.tail1234.ts.net", "worker-a.local",
))
RUNNER_PROVENANCE = frozenset(("scripts/ci/infra-failure-rerun.sh", "scripts/main-ci-triage.sh"))


def fixture_file(path: Path) -> bool:
    name = path.name.lower()
    if path.suffix == ".rs":
        return (
            name == "tests.rs" or name.endswith(("_test.rs", "_tests.rs", "_test_support.rs"))
            or any(part in ("tests", "test_support") for part in path.parts[:-1])
        )
    return (
        path.suffix == ".py" and name.startswith("test_")
        or path.suffix in (".ts", ".tsx", ".js", ".jsx") and (".test." in name or ".spec." in name)
    )


def fixture_rules(line: str) -> set[str]:
    allowed = set()
    if all(match[1].lower() in (HOME_EXAMPLES | FIXTURE_HOME_NAMES) for match in USER_HOME.finditer(line)):
        allowed.add("private-home")
    if all(match[0].lower() in FIXTURE_HOST_NAMES for match in HOST_ALIAS.finditer(line)):
        allowed.add("private-host")
    if all(match[0].lower() == FIXTURE_REPO for match in PRIVATE_REPO.finditer(line)):
        allowed.add("private-repo-default")
    if all(host.lower() in FIXTURE_NETWORK_HOSTS for match in NETWORK_HOST.finditer(line)
           if private_address(host := match["host"] or match["default"])):
        allowed.add("private-network-default")
    allowed.add("private-role-default")
    return allowed


def scan_portable(root: Path, paths: list[Path]) -> int:
    count = hits = 0
    for relative in paths:
        shown = relative.as_posix()
        bad_path = path_rules(shown)
        if bad_path:
            shown = f"{relative.parts[0]}/<redacted>" if len(relative.parts) > 1 else "<redacted>"
        for rule in sorted(bad_path):
            print(f"{shown}:1: {rule}", file=sys.stderr)
        hits += len(bad_path)
        path = root / relative
        if any((root / part).is_symlink() for part in (relative, *relative.parents)):
            continue
        if not path.is_file():
            continue
        try:
            raw = path.read_bytes()
        except OSError:
            print(f"{shown}:1: unable-to-read", file=sys.stderr)
            hits += 1
            continue
        if b"\0" in raw:
            continue
        try:
            content = raw.decode("utf-8")
        except UnicodeError:
            continue
        count += 1
        lines = content.splitlines()
        inferred_fixture = fixture_file(relative)
        runtime_lines = None
        for line_no, line in enumerate(lines, 1):
            rules = portable_rules(relative.as_posix(), line)
            if rules and relative.suffix == ".rs" and not inferred_fixture and runtime_lines is None:
                try:
                    runtime_lines = blank_test_modules(content).splitlines()
                except ParseError:
                    runtime_lines = lines
            fixture = inferred_fixture or runtime_lines is not None and (
                line_no <= len(runtime_lines) and not runtime_lines[line_no - 1].strip() and bool(line.strip())
            )
            if fixture and rules:
                rules.difference_update(fixture_rules(line))
                if relative.as_posix() == "src/services/operator_connectors.rs" and line.strip() == VAULT_FIXTURE_LINE:
                    rules.discard("private-vault-fallback")
            if relative.as_posix() in RUNNER_PROVENANCE and "private-home" in rules:
                if all(match[1] == "runner" and line[match.end():].startswith("/work/") for match in USER_HOME.finditer(line)):
                    rules.discard("private-home")
            hits += len(rules)
            for rule in sorted(rules):
                print(f"{shown}:{line_no}: {rule}", file=sys.stderr)
    print(f"Portable paths: {hits} hit(s) in {count} tracked or explicit text file(s)")
    return int(hits != 0)


def scan_skills(root: Path, private_terms: Path | None) -> int:
    skills = root / "skills"
    patterns = list(SKILL_PATTERNS)
    if private_terms is not None:
        patterns.extend(
            ("local-private-term", re.compile(re.escape(term), re.IGNORECASE))
            for line in private_terms.read_text(encoding="utf-8").splitlines()
            if (term := line.strip()) and not term.startswith("#")
        )

    if skills.is_symlink() or not skills.is_dir():
        print("ERROR: skills/ must be a directory in the checkout", file=sys.stderr)
        return 1
    count = hits = 0
    for path in sorted(skills.rglob("*")):
        # A symlink may point outside the public tree. Do not read its target.
        if path.is_symlink() or not (path.is_file() or path.is_dir()):
            print("ERROR: non-regular entry in skills/", file=sys.stderr)
            hits += 1
            continue
        rel = path.relative_to(skills).as_posix()
        if any(pattern.search(rel) for _, pattern in patterns):
            print("ERROR: private value in a skills/ path", file=sys.stderr)
            hits += 1
            shown = "skills/<redacted>"
        else:
            shown = f"skills/{rel}"
        if path.is_dir():
            continue
        count += 1
        try:
            for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
                for label, pattern in patterns:
                    if pattern.search(line):
                        hits += 1
                        print(f"{shown}:{number}: {label}", file=sys.stderr)
        except (OSError, UnicodeError):
            hits += 1
            print(f"{shown}: cannot scan as UTF-8 text", file=sys.stderr)
    print(f"Skills privacy: {hits} hit(s) in {count} file(s)")
    return int(hits != 0 or count == 0)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path.cwd())
    parser.add_argument("--skills-only", action="store_true", help="Scan the entire skills/ tree only")
    parser.add_argument("--private-terms", type=Path, help="Optional local file of additional literals, one per line")
    parser.add_argument("paths", nargs="*", type=Path, help="Explicit files to scan instead of the default deployable set")
    args = parser.parse_args(argv)

    spelled_root = Path(os.path.abspath(args.root))
    root = spelled_root.resolve()
    if args.paths and (args.skills_only or args.private_terms is not None):
        parser.error("explicit paths cannot be combined with a skills check")
    skills_status = scan_skills(root, args.private_terms) if not args.paths else 0
    if args.skills_only:
        return skills_status
    try:
        if args.paths:
            paths = []
            for value in args.paths:
                path = Path(os.path.abspath(value))
                anchor = spelled_root if path.is_relative_to(spelled_root) else root
                paths.append(path.relative_to(anchor))
        else:
            paths = tracked_paths(root)
    except (ValueError, subprocess.CalledProcessError, OSError, UnicodeError):
        print("ERROR: cannot enumerate paths inside the checkout", file=sys.stderr)
        return 1
    return scan_portable(root, paths) or skills_status


if __name__ == "__main__":
    raise SystemExit(main())

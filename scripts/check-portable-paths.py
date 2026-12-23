#!/usr/bin/env python3
"""Check deployable source and public skills for operator-specific values."""

from __future__ import annotations

import argparse
import ipaddress
import os
import re
import subprocess
import sys
from pathlib import Path

from generate_env_reference import ParseError, blank_test_modules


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

TREES = ("src", "crates", "scripts", "dashboard", "policies", "routines", "tests", "docs")
NON_UTF8_SAMPLES = frozenset(("tests/fixtures/relay_obligation/malformed_and_nonobject.jsonl",
                               "tests/fixtures/relay_obligation/partial_line_multibyte.jsonl"))
SINGLE_FILES = ("Makefile", "agentdesk.example.yaml")
BINARY_SUFFIXES = frozenset((".gif", ".ico", ".jpg", ".jpeg", ".png", ".woff", ".woff2", ".ttf", ".webp"))
USER_HOME = re.compile(r"(?:file://|(?<![\w./-]))(?:/(?:Users|home)/|/?[A-Z]:[\\/]+Users[\\/]+|/mnt/[a-z]/Users/)([\w][\w.-]*)", re.I)
HOME_EXAMPLES = frozenset(("replace_me", "user", "me", "example"))
HOST_ALIAS = re.compile(r"(?<![\w-])(?:mac-?(?:book(?:-pro)?|mini)|win-(?:desktop|wsl))(?:-[a-z0-9_]+)*(?![\w-])", re.I)
HOST_CONTEXT = re.compile(r"(?:https?://|ssh://|postgres(?:ql)?://|\b(?:ssh|scp)\s|\b(?:host(?:name)?|node(?:_id)?|instance_id|peer|target|endpoint)(?:[\w-]*)(?:[\s\"]*)[:=]|\$\{[A-Za-z0-9_]+:-)", re.I)
NETWORK_HOST = re.compile(
    r"(?:https?|ssh|postgres(?:ql)?)://(?:[^/\s\"'@]{1,250}@)?"
    r"(?P<host>\[[0-9a-f:.]+\]|[a-z0-9.-]{1,253})"
    r"|(?<![a-z0-9.-])(?P<default>(?:[0-9]{1,3}\.){3}[0-9]{1,3}"
    r"|\[[0-9a-f:.]+\]|(?:[0-9a-f]{0,4}:){2,7}[0-9a-f:.]{0,18}"
    r"|[a-z0-9.-]{1,240}\.(?:ts\.net|local)\.?)(?=[:\s\"'}/;,]|$)",
    re.I,
)
NETWORK_DEFAULT = re.compile(r"\b(?:PGHOST|PG_TUNNEL_(?:HOST|SSH_TARGET)|[A-Za-z0-9_]*(?:_HOST|_URL|_ENDPOINT|_ORIGIN|_PEER|_NODE|_SSH_TARGET))\s*=|\$\{[A-Za-z0-9_]+:-", re.I)
PRIVATE_NETS = tuple(ipaddress.ip_network(value) for value in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "100.64.0.0/10", "fc00::/7"))
VAULT_LAYOUT = re.compile(r"\b(?:Obsidian|Remote)Vault\b", re.I)
VAULT_FALLBACK = re.compile(r"\$HOME|~/|Path\.home|\bhome\.join|\.join\(|\$\{[^}]*:-|os\.getenv|=\s*[\"']", re.I)
PRIVATE_SIGNING = re.compile(r"\bcom\.itismyfield\.agentdesk\b|Developer ID Application:\s*[A-Za-z][^\n\"]+\s+\([A-Z0-9]{10}\)", re.I)
PRIVATE_REPO = re.compile(r"(?<![\w.-])itismyfield/(?!AgentDesk(?:\.git)?(?![\w.-]))[\w.-]+", re.I)
REPO_DEFAULT = re.compile(r"--repo\b|github\.com|(?:repo|repository).{0,25}(?:=|:)|\$\{[^}]*:-", re.I)
VAULT_REFERENCE = re.compile(r"\bop://[\w.-]+/[\w.-]+/", re.I)
LITERAL_CREDENTIAL = re.compile(r"\b(?:gh[pousr]_|github_pat_|sk-)[A-Za-z0-9_-]{16,}\b|\b(?:tskey-[A-Za-z0-9_-]{10,}|(?:AIza|mfa\.)[A-Za-z0-9_-]{30,})\b", re.I)
PIN_LEDGER = re.compile(r"scripts/test_only_module_skip_pin\.d/(?:mac-book-7353|mac-mini-(?:6871|7272|7339|7353|8127|8464)|win-wsl-8705)-[a-z0-9_]+\.txt")
PUBLIC_PIN_LINK = re.compile(r"https://github\.com/itismyfield/AgentDesk/blob/[a-f0-9]{40}/" + PIN_LEDGER.pattern)
PRIVATE_AGENT = re.compile(r"[=!]==?\s*[\"']personal-[\w-]+[\"']")
FIXTURE_HOME_NAMES = frozenset(("alice", "config.toml", "elsewhere", "fake", "fakeuser", "operator", "private", "remote", "space_head", "u", "x", "xdg"))
FIXTURE_HOST_NAMES = frozenset(("mac-book", "mac-book-endpoint", "mac-book-release", "mac-mini", "mac-mini-endpoint", "mac-mini-release", "macbook", "win-desktop", "win-wsl"))
FIXTURE_NETWORK_HOSTS = frozenset((
    "10.0.0.5", "100.64.0.1", "100.64.0.5", "100.64.0.7", "100.64.0.9", "100.64.0.11",
    "192.168.0.1", "192.168.1.20", "192.168.1.99",
    "mac-book.local", "mac-mini.tail1234.ts.net", "mac-mini.tail9999.ts.net",
    "node-a.tail1234.ts.net", "worker-a.local",
))
RUNNER_PROVENANCE = frozenset(("scripts/ci/infra-failure-rerun.sh", "scripts/main-ci-triage.sh"))
PUBLIC_CATALOG = "https://agentdesk.local/a2ui/catalogs/release-notes/v1/catalog.json"
CATALOG_REFERENCES = frozenset((
    "dashboard/src/components/release-notes/releaseNotesCatalog.tsx",
    "dashboard/src/components/release-notes/ReleaseNoteSurface.test.tsx",
    "scripts/check-portable-paths.py",
))
PUBLIC_KIT = "itismyfield/agentdesk-ui-kit"


def tracked_paths(root: Path) -> list[Path]:
    top = subprocess.check_output(["git", "-C", str(root), "rev-parse", "--show-toplevel"], stderr=subprocess.DEVNULL)
    if Path(os.fsdecode(top.rstrip(b"\r\n"))).resolve() != root:
        raise ValueError("portable defaults require a checkout root")
    names = subprocess.check_output(
        ["git", "-C", str(root), "ls-files", "--cached", "-z", "--", *TREES, *SINGLE_FILES],
        stderr=subprocess.DEVNULL,
    )
    return sorted({Path(os.fsdecode(name)) for name in names.split(b"\0") if name})


def private_address(host: str) -> bool:
    try:
        address = ipaddress.ip_address(host.strip("[]"))
    except ValueError:
        return host.lower().rstrip(".").endswith((".ts.net", ".local"))
    if isinstance(address, ipaddress.IPv6Address) and address.ipv4_mapped is not None:
        address = address.ipv4_mapped
    return any(address in net for net in PRIVATE_NETS)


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


def portable_rules(path: str, line: str, fixture: bool) -> set[str]:
    hits = set()
    lower = line.lower()
    homes = HOME_EXAMPLES | FIXTURE_HOME_NAMES if fixture else HOME_EXAMPLES
    for match in USER_HOME.finditer(line):
        if match[1].lower() in homes:
            continue
        if path in RUNNER_PROVENANCE and match[1] == "runner" and line[match.end():].startswith("/work/"):
            continue
        hits.add("private-home")
    replay_artifact = path.startswith("docs/e2e-continuous/s0-replay.")
    host_context = replay_artifact or HOST_CONTEXT.search(line) or NETWORK_DEFAULT.search(line)
    aliases = HOST_ALIAS.finditer(PUBLIC_PIN_LINK.sub("", line) if path.startswith("docs/") else line) if host_context else ()
    if replay_artifact and re.search(r"(?<![\w.-])discord_[a-f0-9]{16}(?![\w.-])", line, re.I):
        hits.add("private-bot-hash-dir")
    if any(not fixture or match[0].lower() not in FIXTURE_HOST_NAMES for match in aliases):
        hits.add("private-host")
    if "vault" in lower and VAULT_LAYOUT.search(line) and VAULT_FALLBACK.search(line):
        legacy_migration = path == "scripts/portable-operator-migration-dry-run.py" and line.strip() == 'previous = args.obsidian_vault_root / "RemoteVault"'
        regression = path == "src/services/operator_connectors.rs" and fixture and line.strip() == 'let remote = root.join("ObsidianVault").join("RemoteVault");'
        rule_definition = path == "scripts/check-portable-paths.py" and line.strip().startswith(("legacy_migration =", "regression ="))
        if not legacy_migration and not regression and not rule_definition:
            hits.add("private-vault-fallback")
    network_line = line.replace(f'"{PUBLIC_CATALOG}"', '""') if path in CATALOG_REFERENCES else line
    default = replay_artifact or any(pattern.search(network_line) for pattern in (HOST_CONTEXT, NETWORK_DEFAULT))
    if "://" in network_line or default:
        for match in NETWORK_HOST.finditer(network_line):
            host = match["host"] or match["default"]
            if (match["host"] or default) and private_address(host) and not (
                fixture and host.lower().rstrip(".") in FIXTURE_NETWORK_HOSTS
            ):
                hits.add("private-network-default")
    if REPO_DEFAULT.search(line):
        for match in PRIVATE_REPO.finditer(line):
            if match[0].lower() != PUBLIC_KIT or not (
                path.startswith("dashboard/src/kit/")
                or path == "scripts/check-portable-paths.py"
            ):
                hits.add("private-repo-default")
    if not fixture and PRIVATE_AGENT.search(line):
        hits.add("private-agent-default")
    if PRIVATE_SIGNING.search(line):
        hits.add("private-signing")
    if VAULT_REFERENCE.search(line):
        hits.add("private-vault-reference")
    if LITERAL_CREDENTIAL.search(line):
        hits.add("literal-credential")
    return hits


def path_rules(path: str) -> set[str]:
    hits = portable_rules(path, path, False)
    if HOST_ALIAS.search(path) and not PIN_LEDGER.fullmatch(path):
        hits.add("private-host")
    if VAULT_LAYOUT.search(path):
        hits.add("private-vault-fallback")
    if USER_HOME.search(path):
        hits.add("private-home")
    return hits


def scan_portable(root: Path, paths: list[Path], private_terms: tuple) -> int:
    count = hits = 0
    for relative in paths:
        rel = relative.as_posix()
        bad_path = path_rules(rel)
        bad_path.update(label for label, pattern in private_terms if pattern.search(rel))
        shown = rel
        if bad_path:
            tree = relative.parts[0]
            shown = f"{tree}/<redacted>" if tree in TREES else "<redacted>"
        for rule in sorted(bad_path):
            print(f"{shown}:1: {rule}", file=sys.stderr)
        hits += len(bad_path)
        path = root / relative
        if ".." in relative.parts or any((root / part).is_symlink() for part in (relative, *relative.parents)):
            print(f"{shown}:1: linked or unsafe path", file=sys.stderr)
            hits += 1
            continue
        if relative.suffix.lower() in BINARY_SUFFIXES:
            continue
        try:
            content = path.read_text(encoding="utf-8", errors="surrogateescape" if rel in NON_UTF8_SAMPLES else "strict")
            if "\0" in content:
                raise ValueError("not text")
        except (OSError, UnicodeError, ValueError):
            print(f"{shown}:1: cannot scan as UTF-8 text", file=sys.stderr)
            hits += 1
            continue
        count += 1
        inferred_fixture = fixture_file(relative)
        runtime_lines = None
        for number, line in enumerate(content.splitlines(), 1):
            rules = portable_rules(rel, line, inferred_fixture)
            if rules and relative.suffix == ".rs" and not inferred_fixture:
                if runtime_lines is None:
                    try:
                        runtime_lines = blank_test_modules(content).splitlines()
                    except ParseError:
                        runtime_lines = []
                if number <= len(runtime_lines) and not runtime_lines[number - 1].strip() and line.strip():
                    rules = portable_rules(rel, line, True)
            rules.update(label for label, pattern in private_terms if pattern.search(line))
            for rule in sorted(rules):
                print(f"{shown}:{number}: {rule}", file=sys.stderr)
            hits += len(rules)
    print(f"Portable paths: {hits} hit(s) in {count} tracked or explicit text file(s)")
    return int(hits != 0)


def scan_skills(root: Path, private_terms: tuple) -> int:
    skills = root / "skills"
    patterns = (*SKILL_PATTERNS, *private_terms)

    if skills.is_symlink() or not skills.is_dir():
        print("ERROR: skills/ must be a directory in the checkout", file=sys.stderr)
        return 1
    count = hits = 0
    for path in sorted(skills.rglob("*")):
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
    parser.add_argument("paths", nargs="*", type=Path, help="Explicit files to scan instead of the default trees")
    args = parser.parse_args(argv)
    if args.paths and args.skills_only:
        parser.error("explicit paths cannot be combined with --skills-only")
    root = args.root.resolve()
    spelled_root = Path(os.path.abspath(args.root))
    try:
        terms = tuple(
            ("local-private-term", re.compile(re.escape(term), re.I))
            for line in args.private_terms.read_text(encoding="utf-8").splitlines()
            if (term := line.strip()) and not term.startswith("#")
        ) if args.private_terms else ()
    except (OSError, UnicodeError):
        print("ERROR: cannot read the local private-terms file", file=sys.stderr)
        return 1
    skills_status = scan_skills(root, terms) if not args.paths else 0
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
    return scan_portable(root, paths, terms) or skills_status


if __name__ == "__main__":
    raise SystemExit(main())

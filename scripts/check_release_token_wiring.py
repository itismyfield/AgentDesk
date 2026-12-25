#!/usr/bin/env python3
"""Observe release Cargo wiring in an isolated, stub-only deployment fixture."""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

REPO = Path(__file__).resolve().parents[1]
DEPLOY_END = "\n_clean_release_build_cache_after_staging\n"
DEPLOY_MODULES = (
    "lib/deploy_sign_config.sh", "lib/deploy_source.sh", "lib/deploy_rollback.sh",
    "lib/deploy_pg_tunnel.sh", "lib/deploy_peers.sh", "lib/deploy_schema_order.sh",
    "lib/deploy_lock.sh", "lib/deploy_assets.sh",
)
# Shell files deploy-release.sh sources, copied verbatim into the dry repo.
HELPERS = ("lib/deploy_allow_degraded.sh", "lib/deploy_preexisting_degraded.sh",
           "lib/deploy_peer_verdict.sh", "lib/deploy_runtime_guide.sh", "lib/dashboard_build_commit.sh",
           "lib/deploy_routines.sh", "e2e/post_deploy_smoke.sh", "e2e/post_deploy_smoke_log.sh",
           *DEPLOY_MODULES)
DEFAULTS = """
ADK_DEFAULT_PORT=1
setup_sccache_env() { return 1; }
_preflight_resource_contention() { return 0; }
_restart_report_origin() { return 0; }
"""
SHELL_ENV = """
readonly HOME PATH TMPDIR AGENTDESK_ROOT_DIR
kill() { printf '%s\\n' 'builtin kill forbidden' >> "$DRY_ROOT/blocked"; return 97; }
command_not_found_handle() {
    printf 'unknown command: %s\\n' "$*" >> "$DRY_ROOT/blocked"
    return 97
}
readonly -f kill command_not_found_handle
"""
STUBS = """cargo python3 bash rustc dirname uname sed git curl jq npm node mkdir
cp rm rsync chmod touch mktemp xattr codesign ps launchctl ssh tmux nohup env
lockf flock security gh cat head tail tr awk find sort shasum sha256sum date
mv stat strings sleep id lsof chflags ruby psql cksum install pgrep pkill
basename ln wc hostname cmp grep""".split()


def copy_helpers(repo: Path, scripts: Path) -> None:
    for helper in HELPERS:
        target = scripts / helper
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(repo / "scripts" / helper, target)


def prepare(root: Path, repo: Path, script: str) -> dict[str, str]:
    """Copy reviewed shell inputs; replace only the deploy tail and dependencies."""
    source = (repo / "scripts" / script).read_text()
    if script == "deploy-release.sh":
        if source.count(DEPLOY_END) != 1:
            raise ValueError("dry boundary: expected one deploy cleanup completion")
        source = source.split(DEPLOY_END)[0] + DEPLOY_END
    for name in ("bin", "home", "tmp", "repo/scripts", "repo/skills", "repo/policies",
                 "repo/dashboard/dist", "release/bin", "target"):
        (root / name).mkdir(parents=True)
    scripts = root / "repo/scripts"
    (scripts / script).write_text(source + '\nprintf complete > "$DRY_ROOT/completed"\n')
    (scripts / "_defaults.sh").write_text(DEFAULTS)
    shutil.copyfile(repo / "scripts/release_source.py", scripts / "release_source.py")
    copy_helpers(repo, scripts)
    (root / "shell-env").write_text(SHELL_ENV)
    (root / "repo/dashboard/dist/index.html").write_text("dry dashboard")
    token_source = (repo / "scripts/build_token.py").read_text()
    canonical = 'CANONICAL_TOKEN_PATH = "/tmp/adk-build-token.lock"'
    if token_source.count(canonical) != 1:
        raise ValueError("dry token: cannot relocate canonical token")
    (scripts / "build_token.py").write_text(token_source.replace(
        canonical, f"CANONICAL_TOKEN_PATH = {str(root / 'token')!r}"))
    stub = (Path(__file__).with_name("release_token_dry_stub.py")).read_text()
    executable = root / "bin" / STUBS[0]
    executable.write_text(f"#!{sys.executable} -IS\n" + stub)
    executable.chmod(0o700)
    for name in STUBS[1:]:
        (root / "bin" / name).hardlink_to(executable)
    return {
        "HOME": str(root / "home"), "PATH": str(root / "bin"),
        "TMPDIR": str(root / "tmp"), "DRY_ROOT": str(root),
        "BASH_ENV": str(root / "shell-env"), "LC_ALL": "C",
        "CARGO_TARGET_DIR": str(root / "target"), "RUSTC_WRAPPER": "",
        "CARGO_BUILD_RUSTC_WRAPPER": "", "ADK_BUILD_TOKEN_WAIT_TIMEOUT_SECS": "5",
        "AGENTDESK_ROOT_DIR": str(root / "release"),
        "AGENTDESK_DEPLOY_NO_DETACH": "1", "AGENTDESK_DEPLOY_LOCK_HELD": "1",
        "AGENTDESK_CODESIGN_IDENTITY": "-", "AGENTDESK_ALLOW_ADHOC_RELEASE_SIGN": "1",
        "AGENTDESK_BUNDLE_ID": "org.example.agentdesk",
        "AGENTDESK_DEPLOY_SKIP_FRESHNESS": "1",
    }


def observe(repo: Path, script: str, profile: str, *, evidence: Path | None = None,
            target: str | None = None, legacy_checkout: bool = False) -> dict:
    with tempfile.TemporaryDirectory(prefix="adk-release-dry-") as temp:
        root = Path(temp).resolve()
        env = prepare(root, repo, script)
        script_dir = root / "repo/scripts"
        if legacy_checkout:
            if script != "deploy-release.sh":
                raise ValueError("legacy checkout fixture requires deploy-release.sh")
            tool_dir = root / "tools/scripts"
            shutil.copytree(script_dir, tool_dir)
            for name in DEPLOY_MODULES:
                (script_dir / name).unlink()
            script_dir = tool_dir
            env["AGENTDESK_REPO_DIR"] = str(root / "repo")
            legacy_token = root / "repo/scripts/build_token.py"
            token = legacy_token.read_text()
            entry = "def main(argv: Sequence[str]) -> int:\n"
            if token.count(entry) != 1:
                raise ValueError("legacy checkout fixture requires exactly one token entrypoint")
            legacy_token.write_text(token.replace(
                entry, entry + "    if argv[1:2] == ['--release-source']:\n"
                "        raise FileNotFoundError('--release-source')\n",
            ))
            (root / "repo/scripts/release_source.py").unlink()
        args = ["--fast"] if profile == "release-fast" else []
        if script == "build-release.sh":
            target = target or "aarch64-apple-darwin"
            args = ["--profile", profile, "--target", target]
        result = subprocess.run(["/bin/bash", str(script_dir / script), *args],
                                cwd=script_dir.parent, env=env, text=True,
                                capture_output=True, timeout=30)
        log = root / "events.jsonl"
        events = [json.loads(line) for line in log.read_text().splitlines()] if log.exists() else []
        cargo = [event for event in events if event["command"] == "cargo"]
        errors = []
        if result.returncode or not (root / "completed").exists():
            errors.append(f"dry execution incomplete: exit={result.returncode}")
        if (root / "blocked").exists():
            errors.append("dry safety: " + (root / "blocked").read_text().strip())
        for call in cargo:
            if call["release"] and not call["held"]:
                errors.append(f"release cargo outside build token: {call['argv']}")
        phases = {call["argv"][0] for call in cargo if call["release"]}
        builds = sum(call["argv"][:1] == ["build"] for call in cargo)
        if builds > 1:
            errors.append(f"dry coverage: expected one Cargo build, observed {builds}")
        required = {"build", "clean"} if script == "deploy-release.sh" else {"build"}
        if not required <= phases:
            errors.append(f"dry coverage: missing Cargo phases {sorted(required - phases)}")
        records = [json.loads(path.read_text()) for path in (root / "release/bin").glob("*.source.json")]
        report = {"script": script, "profile": profile, "target": target, "errors": errors,
                  "staged_records": records, "builds": builds,
                  "cargo": cargo, "events": events, "stdout": result.stdout, "stderr": result.stderr}
        if evidence:
            evidence.mkdir(parents=True, exist_ok=True)
            name = f"{script}-{profile}-{target or 'native'}.json"
            (evidence / name).write_text(json.dumps(report, indent=2) + "\n")
        return report


NATIVE_MATRIX = [(script, profile) for script in ("build-release.sh", "deploy-release.sh")
                 for profile in ("release", "release-fast")]


def native_reports(repo, observer, **options):
    with ThreadPoolExecutor(max_workers=4) as pool:
        pending = {key: pool.submit(observer, repo, *key, **options) for key in NATIVE_MATRIX}
        return {key: future.result() for key, future in pending.items()}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo-root", type=Path, default=REPO)
    parser.add_argument("--evidence", type=Path)
    args = parser.parse_args()
    failed = False
    for (script, profile), report in native_reports(args.repo_root, observe, evidence=args.evidence).items():
        for error in report["errors"]:
            print(f"{script} {profile}: {error}", file=sys.stderr)
        failed |= bool(report["errors"])
        print(f"{script} {profile}: {report['builds']} Cargo build call(s), "
              f"{len(report['cargo'])} total Cargo invocations, "
              f"{'FAIL' if report['errors'] else 'PASS'}")
    return int(failed)


if __name__ == "__main__":
    raise SystemExit(main())

from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from urllib.parse import quote

if __package__:
    from .adapters import decision_unit_cost
    from .assembler import SHA, PullRequestError, assemble, attach_skill, changes, read_side, skill_path
    from .dataset import PORTABLE_ID, EvalError, external_file_path, load_dataset, write_external_json
    from .run_eval import DATASET_ENV, REPOSITORY, Parser, compare, render
else:
    from adapters import decision_unit_cost
    from assembler import SHA, PullRequestError, assemble, attach_skill, changes, read_side, skill_path
    from dataset import PORTABLE_ID, EvalError, external_file_path, load_dataset, write_external_json
    from run_eval import DATASET_ENV, REPOSITORY, Parser, compare, render

MARKER = "<!-- adk-prompt-eval -->"
REPO = re.compile(r"[A-Za-z0-9-]+/[A-Za-z0-9_.-]+")
STATE_KEY = re.compile(r"[a-z0-9_.-]+/[a-z0-9_.-]+#[1-9][0-9]*@[0-9a-f]{40}")


def api(endpoint, *, paginate=False, method=None, data=None):
    command = ["gh", "api"]
    if paginate:
        command.extend(["--paginate", "--slurp"])
    if method:
        command.extend(["--method", method])
    command.append(endpoint)
    if data is not None:
        command.extend(["--input", "-"])
    gh_env = {name: os.environ[name] for name in (
        "HOME", "USERPROFILE", "PATH", "SystemRoot", "SYSTEMROOT", "WINDIR",
        "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME", "GH_CONFIG_DIR",
        "GH_TOKEN", "GITHUB_TOKEN", "LANG", "LC_ALL", "TMPDIR", "TEMP", "TMP",
    ) if name in os.environ}
    proc = subprocess.run(
        command, input=json.dumps(data) if data is not None else "",
        capture_output=True, text=True, encoding="utf-8", timeout=90, cwd=Path(REPOSITORY.anchor),
        env=gh_env | {"GH_HOST": "github.com", "GH_PROMPT_DISABLED": "1", "GH_PAGER": "cat"},
    )
    if proc.returncode:
        raise EvalError("GitHub request failed")
    response = json.loads(proc.stdout)
    if paginate:
        if not isinstance(response, list) or not all(isinstance(page, list) for page in response):
            raise EvalError("invalid GitHub pagination response")
        return [row for page in response for row in page]
    return response


def matching(pr, repo):
    return pr["state"] == "open" and all(
        (pr[side].get("repo") or {}).get("full_name", "").lower() == repo.lower()
        and (pr[side].get("repo") or {}).get("fork") is not True
        for side in ("head", "base")
    )


def pin(pr):
    value = pr["base"]["sha"], pr["head"]["sha"]
    if not all(SHA.fullmatch(sha) for sha in value):
        raise PullRequestError("invalid immutable PR refs")
    return value


def verify(repository, repo, number, refs):
    current = api(f"{repository}/pulls/{number}")
    if current["number"] != number or not matching(current, repo) or pin(current) != refs:
        raise PullRequestError("PR changed while evaluating; rerun the watcher")
    return current


def selection(repository, refs, count):
    if type(count) is not int or count > 300:
        raise PullRequestError("incomplete pinned PR file list")
    base, head = refs
    response = api(f"{repository}/compare/{base}...{head}")
    merge_base = response["merge_base_commit"]["sha"]
    if not SHA.fullmatch(merge_base):
        raise PullRequestError("invalid merge base in pinned comparison")
    files = response["files"]
    if not isinstance(files, list) or count != len(files):
        raise PullRequestError("incomplete pinned PR file list")
    return (merge_base, head), changes(files)


@contextmanager
def state_lock(path):
    flags = os.O_CREAT | os.O_RDWR | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    handle = os.open(path, flags, 0o600)
    with os.fdopen(handle, "r+b") as guard:
        if os.name == "nt":
            import msvcrt

            if os.fstat(guard.fileno()).st_size == 0:
                guard.write(b"\0")
                guard.flush()
            guard.seek(0)
            msvcrt.locking(guard.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl

            fcntl.flock(guard, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield


def load_state(path):
    value = json.loads(path.read_text(encoding="utf-8")) if path.exists() else []
    if not isinstance(value, list) or not all(isinstance(key, str) and STATE_KEY.fullmatch(key) for key in value):
        raise EvalError("invalid watcher state")
    return set(value)


def evaluate(cases, before, after, cache, default_agent, price):
    if __package__:
        from .adapters import ClaudeCliGenerator, DecisionApiJudge, DecisionDisabledError, LoopbackApi
    else:
        from adapters import ClaudeCliGenerator, DecisionApiJudge, DecisionDisabledError, LoopbackApi

    local = LoopbackApi.from_env()
    assembled = {}
    baseline, candidate = [], []
    for case in cases:
        agent = case.agent_id or default_agent
        if not agent or not PORTABLE_ID.fullmatch(agent):
            raise EvalError("provide a valid --agent or agent_id for every dataset row")
        if agent not in assembled:
            audit = local.get(f"/api/agents/{quote(agent, safe='')}/prompt-audit")
            if audit.get("agent_id") != agent:
                raise EvalError("prompt audit returned a different evaluation agent")
            assembled[agent] = assemble(audit, before, before), assemble(audit, after, before)
        left, right = assembled[agent]
        if case.skill and skill_path(case.skill) not in before:
            left, right = (attach_skill(side, case.skill) for side in (left, right))
        baseline.append(left)
        candidate.append(right)
    generator = ClaudeCliGenerator()
    judge = DecisionApiJudge(local, unit_cost_usd=price)
    try:
        result = compare(cases, baseline, candidate, generator, judge, cache=cache,
                         confirm_regressions=True)
    except DecisionDisabledError:
        return f"{MARKER}\n\nPrompt evaluation skipped (decision_disabled)."
    report = result.report()
    report["uncertain_rows"] = []
    return f"{MARKER}\n\n{render(report, 'markdown')}"


def owned(comment, user):
    return (comment.get("user") or {}).get("id") == user


def positive_int(value):
    return type(value) is int and value > 0


def publish(repository, repo, number, refs, body, user):
    endpoint = f"{repository}/issues/{number}/comments"
    matches = [comment for comment in api(f"{endpoint}?per_page=100", paginate=True)
               if owned(comment, user) and comment.get("body", "").split("\n", 1)[0] == MARKER]
    if len(matches) > 1 or (matches and not positive_int(matches[0].get("id"))):
        raise PullRequestError("cannot identify one owned evaluation comment")
    verify(repository, repo, number, refs)
    if matches:
        comment_id = matches[0]["id"]
        result = api(f"{repository}/issues/comments/{comment_id}", method="PATCH", data={"body": body})
        if result.get("id") != comment_id:
            raise EvalError("GitHub did not confirm the comment update")
    else:
        result = api(endpoint, method="POST", data={"body": body})
    if not positive_int(result.get("id")) or not owned(result, user) or result.get("body") != body:
        raise EvalError("GitHub did not confirm the owned comment")


def watch(args, cases, state, cache):
    repository = f"repos/{args.repo}"
    done = load_state(state)
    affected = published = skipped = failed = 0
    user = None
    for pr in api(f"{repository}/pulls?state=open&per_page=100", paginate=True):
        if not matching(pr, args.repo):
            continue
        number = pr["number"]
        if not positive_int(number):
            raise EvalError("invalid PR number")
        try:
            refs = pin(pr)
            key = f"{args.repo.lower()}#{number}@{refs[1]}"
            if key in done:
                skipped += 1
                continue
            snapshot = verify(repository, args.repo, number, refs)
            commits, paths = selection(repository, refs, snapshot["changed_files"])
            if not paths:
                continue
            affected += 1
            if not args.run:
                continue
            before, after = (read_side(api, repository, commit, paths, side)
                             for side, commit in enumerate(commits))
            if any(before[path] is None and after[path] is None for path in paths):
                raise PullRequestError("changed skill has no SKILL.md in either pinned commit")
            if before == after:
                continue
            verify(repository, args.repo, number, refs)
            if user is None:
                user = api("user")["id"]
                if not positive_int(user):
                    raise EvalError("unable to identify the authenticated GitHub account")
            body = evaluate(cases, before, after, cache, args.agent, args.decision_unit_cost_usd)
            publish(repository, args.repo, number, refs, body, user)
            done.add(key)
            write_external_json(state, sorted(done))
            published += 1
        except PullRequestError as error:
            failed += 1
            print(f"prompt eval: PR #{number}: {error}", file=sys.stderr)
    summary = f"published {published}" if args.run else f"dry-run found {affected} eligible changes"
    print(f"prompt eval: {summary}; already evaluated {skipped}")
    if failed:
        raise EvalError(f"{failed} failed PR evaluations")


def main(argv=None):
    parser = Parser(description="Watch same-repository PRs for prompt changes.")
    parser.add_argument("--repo", required=True)
    parser.add_argument("--dataset", default=os.getenv(DATASET_ENV))
    parser.add_argument("--agent", default=os.getenv("ADK_PROMPT_EVAL_AGENT"))
    parser.add_argument("--state-file", required=True)
    parser.add_argument("--baseline-cache")
    parser.add_argument("--decision-unit-cost-usd", type=float, metavar="USD")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--run", action="store_true")
    mode.add_argument("--dry-run", action="store_true")
    try:
        args = parser.parse_args(argv)
        if args.run or args.decision_unit_cost_usd is not None:
            args.decision_unit_cost_usd = decision_unit_cost(args.decision_unit_cost_usd)
        if args.agent and not PORTABLE_ID.fullmatch(args.agent):
            raise EvalError("evaluation agent must match the portable identifier format")
        if not REPO.fullmatch(args.repo) or args.repo.rsplit("/", 1)[1] in {".", ".."}:
            raise EvalError("provide an explicitly trusted owner/repository")
        if not args.dataset or (args.run and not args.baseline_cache):
            raise EvalError("provide an external dataset and, on --run, an external baseline cache")
        dataset = external_file_path(args.dataset, REPOSITORY, must_exist=True)
        state = external_file_path(args.state_file, REPOSITORY)
        cache = external_file_path(args.baseline_cache, REPOSITORY) if args.baseline_cache else None
        lock = external_file_path(state.with_name(state.name + ".lock"), REPOSITORY)
        selected = [path for path in (dataset, state, cache, lock) if path is not None]
        if len(set(selected)) != len(selected) or any(
            first.exists() and second.exists() and first.samefile(second)
            for i, first in enumerate(selected) for second in selected[i + 1:]
        ):
            raise EvalError("dataset, state, lock and cache must be separate files")
        cases = load_dataset(dataset, REPOSITORY)
        if args.run:
            with state_lock(lock):
                watch(args, cases, state, cache)
        else:
            watch(args, cases, state, cache)
        return 0
    except EvalError as error:
        print(f"prompt eval: {error}", file=sys.stderr)
    except (OSError, TypeError, KeyError, ValueError, AttributeError, subprocess.SubprocessError):
        print("prompt eval: invalid response or unavailable external input", file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main())

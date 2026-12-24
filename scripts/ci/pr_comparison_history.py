#!/usr/bin/env python3
"""Fetch enough history for a shallow checkout to know the pull request's true merge base."""

import os
from pathlib import Path
import subprocess

DEPTHS = ("--depth=64", "--depth=256", "--depth=1024", "--unshallow")
MAIN = "+refs/heads/main:refs/remotes/origin/main"


def git(*args, ok=(0,), **options):
    result = subprocess.run(["git", *args], stdout=subprocess.PIPE, text=True, **options)
    if result.returncode not in ok:
        raise RuntimeError(f"git {' '.join(args)} exited {result.returncode}")
    return result.stdout.strip()


def truncated_commits():
    path = Path(git("rev-parse", "--git-path", "shallow"))
    return set(path.read_text().split()) if path.exists() else set()


def merge_bases_are_final(base, head, merge_bases):
    truncated = truncated_commits()
    if not truncated or merge_bases == [base]:
        return True
    return bool(merge_bases) and truncated.isdisjoint(git("rev-list", base, head, "--not", *merge_bases).split())


def fetch_merge_bases(base, head):
    for depth in DEPTHS:
        fetched = subprocess.run(["git", "fetch", "--quiet", "--no-tags", "--filter=tree:0", depth, "origin", base, head, MAIN])
        if fetched.returncode == 0:
            merge_bases = git("merge-base", "--all", base, head, ok=(0, 1)).split()
            if merge_bases_are_final(base, head, merge_bases):
                print(f"{depth}: merge base {' '.join(merge_bases) or 'none'}")
                return merge_bases
    raise SystemExit("cannot fetch the history between the pull request base and head")


def prefetch_files(commits):
    trees = [f"{commit}^{{tree}}" for commit in commits]
    for tree in trees:
        git("cat-file", "-e", tree)
    objects = git("rev-list", "--objects", "--no-object-names", "--missing=print", *trees).splitlines()
    missing = "".join(f"{line[1:]}\n" for line in objects if line.startswith("?"))
    if missing:
        git("-c", "fetch.negotiationAlgorithm=noop", "fetch", "--quiet", "--no-tags", "--no-write-fetch-head",
            "--filter=blob:none", "--stdin", "origin", input=missing)


if __name__ == "__main__":
    comparison = os.environ["BASE_SHA"], os.environ["HEAD_SHA"]
    prefetch_files([*fetch_merge_bases(*comparison), *comparison])

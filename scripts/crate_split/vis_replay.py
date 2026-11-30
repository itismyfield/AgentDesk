#!/usr/bin/env python3
"""Replay saved rustc diagnostics through vistool without cargo (#7353 VIS-KE).

    vis_replay.py --crate KE --edits <manifest> --diags <vistool-X-diags-N.json> [--ignore-test-flag]
    vis_replay.py --resume-filter <recovered manifest> --out <file>

The first form prepares the probe the way vistool does, puts the manifest's `final_edits` back, and runs one
round's verdict (`classify_round`) on the saved diagnostics: new edits, unresolved, residue classes and the
definition sites they pile on. The second keeps the recovered edits whose `before` is still HEAD's line, drops
those HEAD already has (or has wider), and stops (rc 1) on any other mismatch.
"""

import argparse
import json
from pathlib import Path
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import vistool as vt  # noqa: E402

RANK = {"pub": 3, "pub(crate)": 2}


def vis_rank(line):
    """Sum of the visibility tokens on a line (pub 3, pub(crate) 2, other restricted 1)."""
    return sum(RANK.get(re_tok.replace(" ", ""), 1) for re_tok in vt.VIS_TOKEN.findall(line))


def stale(diag, widener, resolver):
    """A visibility diagnostic whose definition line, as rustc quoted it, is no longer the probe's line: the
    edits or a commit since then changed it, so a fresh check would not report it."""
    span = vt.is_vis(diag) and vt.definition_span(diag)
    quoted = span and (span.get("text") or [{}])[0].get("text")
    if not quoted:
        return False
    side, rel = resolver.rel(span["file_name"], Path(diag.get("_root", ".")))
    lines = widener.lines(rel) if side == "lower" else None
    return bool(lines) and 0 < span["line_start"] <= len(lines) and lines[span["line_start"] - 1] != quoted


def replay(repo, partition, crate, edits, diags, ignore_test=False):
    probe = vt.ShadowProbe(repo, partition, crate)
    try:
        layout, resolver = probe.prepare({})
        widener = vt.Widener(layout, probe.lower, probe.upper)
        widener.preload(json.loads(Path(edits).read_text("utf-8")).get("final_edits", []))
        restricted = vt.restricted_defs(layout, widener.lines)
        saved = json.loads(Path(diags).read_text("utf-8"))
        # Saved `_test` values predate the profile.test fix: --ignore-test-flag counts as if none were test-only.
        fresh = {side: [{**d, "_test": False} if ignore_test else d for d in saved[side]
                        if not stale(d, widener, resolver)] for side in ("lower", "upper")}
        r = vt.classify_round(fresh["lower"], fresh["upper"], widener, resolver, probe, restricted)
        r.stale = sum(len(saved[side]) - len(fresh[side]) for side in ("lower", "upper"))
        r.stale += sum("already pub" in u for u in r.unresolved)  # the line is already as wide as asked
        r.unresolved = [u for u in r.unresolved if "already pub" not in u]
        return r, {k: len(v) for k, v in r.residue.items()}
    finally:
        probe.cleanup()


def resume_filter(repo, recovered, out):
    data = json.loads(Path(recovered).read_text("utf-8"))
    head = vt.git_head(repo)
    texts = vt.head_texts(repo, head, sorted({e["file"] for e in data["final_edits"]}), {})
    keep, dropped, bad = [], 0, []
    for e in data["final_edits"]:
        line = texts[e["file"]][e["line"] - 1] if e["line"] <= len(texts[e["file"]]) else None
        if line == e["before"]:
            keep.append(e)
        elif line is not None and vt.VIS_TOKEN.sub("", line) == vt.VIS_TOKEN.sub("", e["after"]) \
                and vis_rank(line) >= vis_rank(e["after"]):
            dropped += 1
        else:
            bad.append(f"{e['file']}:{e['line']} HEAD `{(line or '').strip()}` != before `{e['before'].strip()}`")
    print(f"RESUME_FILTER kept={len(keep)} dropped={dropped} mismatch={len(bad)} head={head[:10]}")
    for b in bad:
        print(f"  MISMATCH {b}")
    if bad:
        return 1
    Path(out).write_text(json.dumps({**data, "head": head, "final_edits": keep}, indent=1, ensure_ascii=False),
                         "utf-8")
    return 0


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--repo", default=".")
    ap.add_argument("--partition", default=str(vt.TOOL_REPO / "scripts" / "crate_split" / "partition.json"))
    ap.add_argument("--crate")
    ap.add_argument("--edits")
    ap.add_argument("--diags")
    ap.add_argument("--ignore-test-flag", action="store_true")
    ap.add_argument("--resume-filter", metavar="RECOVERED")
    ap.add_argument("--out")
    args = ap.parse_args(argv)
    repo = Path(args.repo).resolve()
    if args.resume_filter:
        return resume_filter(repo, args.resume_filter, args.out)
    if not (args.crate and args.edits and args.diags):
        ap.error("--crate, --edits and --diags are required (or --resume-filter with --out)")
    for ignore in ([False, True] if args.ignore_test_flag else [False]):
        r, counts = replay(repo, args.partition, args.crate, args.edits, args.diags, ignore)
        tag = "REPLAY_IGNORE_TEST" if ignore else "REPLAY"
        print(f"{tag} crate={args.crate} stale={r.stale} edits={len(r.edits)} unresolved={len(r.unresolved)} "
              f"lower_err={len(r.low_err)} outside={len(r.outside)} "
              + " ".join(f"{k}={counts.get(k, 0)}" for k in vt.RESIDUES))
        if not ignore:
            for site, n in r.sites.most_common(10):
                print(f"  TOP {site.split(' ')[0]} ×{n} {site.split(' ')[-1]}")
            for u in r.unresolved[:10]:
                print(f"  UNRESOLVED {u[:220]}")
    return 0


if __name__ == "__main__":
    sys.exit(main())

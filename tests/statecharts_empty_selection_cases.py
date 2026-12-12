"""Empty-selection fixtures shared by the TLC check and aggregation CLI tests."""

import json
from collections import Counter
from contextlib import nullcontext
from pathlib import Path
from unittest import mock


def empty_reports(test, count, name="reports"):
    reports = test.repo / name
    reports.mkdir()
    for index in range(count):
        (reports / f"tlc-{index}.json").write_text(json.dumps({
            "shard_index": index, "shard_count": count, "run_attempt": 1, "selected": [],
            "started": 0, "seconds": 0, "results": [], "pending": [], "problems": [],
        }))
    return reports


def assert_documentation_coverage_skip(test) -> None:
    reports = empty_reports(test, 4)
    with mock.patch.object(Path, "rglob", autospec=True, side_effect=Path.rglob) as rglob:
        rc, out, err, checked = test.run_main("--aggregate-reports", str(reports), "--shard-count", "4")
    test.assertEqual(rglob.call_args_list.count(mock.call(test.root.resolve(), "*.cfg")), 1)
    test.assertEqual((rc, err), (0, ""))
    test.assertIn("NO_TARGETS(skip)", out)
    test.assertNotIn("PASS", out)
    checked.assert_not_called()


def assert_documentation_skip(test) -> None:
    reports = test.repo / "reports"
    reports.mkdir()
    summary = test.repo / "summary.md"
    for index in range(4):
        path = reports / f"tlc-{index}.json"
        rc, out, err, checked = test.run_main("--shard-count", "4", "--shard-index", str(index),
                                              "--report-json", str(path), "--summary", str(summary))
        test.assertEqual((rc, err), (0, ""))
        test.assertIn("Selected 0 configs (changed):", out)
        test.assertIn("NO_TARGETS(skip)", out)
        test.assertNotIn("broken=", out)
        test.assertNotIn("| cfg |", out)
        report = json.loads(path.read_text())
        test.assertEqual((report["shard_index"], report["shard_count"]), (index, 4))
        test.assertEqual((report["selected"], report["results"], report["problems"]), ([], [], []))
        checked.assert_not_called()

    aggregate = ("--aggregate-reports", str(reports), "--shard-count", "4", "--summary", str(summary))
    rc, out, err, checked = test.run_main(*aggregate)
    test.assertEqual((rc, err), (0, ""))
    test.assertIn("NO_TARGETS(skip)", out)
    test.assertNotIn("PASS", out + summary.read_text())
    test.assertEqual(summary.read_text().count("NO_TARGETS(skip)"), 5)
    checked.assert_not_called()

    rc, out, err, _ = test.run_main(*aggregate, "--upstream-result", "failure")
    test.assertEqual(rc, 1)
    test.assertIn("TLC matrix result", err)
    test.assertNotIn("NO_TARGETS(skip)", out + err)

    missing = test.root / "M.cfg"
    original = missing.read_bytes()
    missing.unlink()
    try:
        for args in ((), aggregate):
            rc, out, err, _ = test.run_main(*args)
            test.assertEqual(rc, 1)
            test.assertIn("M.cfg: listed in expectations but the file is gone", err)
            test.assertNotIn("NO_TARGETS(skip)", out + err)
    finally:
        missing.write_bytes(original)

    (reports / "tlc-3.json").unlink()
    rc, out, err, _ = test.run_main(*aggregate)
    test.assertEqual(rc, 1)
    test.assertIn("shard coverage mismatch", err)
    test.assertNotIn("NO_TARGETS(skip)", out + err)


def assert_non_model_paths_skip(test) -> None:
    fixture_path = "tests/fixtures/statecharts/expected/M.tsv"
    fixture = test.repo / fixture_path
    fixture.parent.mkdir(parents=True)
    fixture.write_text("original\n", encoding="utf-8")
    test.git("add", "--", fixture_path)
    test.git("commit", "-qm", "list merge fixture")
    test.base = test.git("rev-parse", "HEAD").strip()

    readme_path = "docs/statecharts/README.md"
    (test.repo / readme_path).write_text("documentation change\n", encoding="utf-8")
    fixture.write_text("changed\n", encoding="utf-8")
    test.git("add", "--", readme_path, fixture_path)
    test.git("commit", "-qm", "non-model changes")
    test.assertCountEqual(test.git("diff", "--name-only", f"{test.base}..HEAD").splitlines(),
                          [readme_path, fixture_path])

    reports = empty_reports(test, 1, "non-model-reports")
    for mode, args in (("check", ()), ("coverage", ("--aggregate-reports", str(reports)))):
        with test.subTest(mode=mode):
            rc, out, err, checked = test.run_main(*args)
            test.assertEqual((rc, err), (0, ""))
            test.assertIn("NO_TARGETS(skip)", out)
            test.assertNotIn("PASS", out)
            checked.assert_not_called()


def assert_model_change_failures(test, tlc) -> None:
    reports = empty_reports(test, 1)
    cases = {
        "Unselected.tla": "---- MODULE Unselected ----\n====\n",
        "M.cfg": "INIT Init\nNEXT Next\n\\* Changed config\n",
        test.expected.relative_to(test.root).as_posix(): test.expected.read_text() + "# Changed comment\n",
    }
    for name, content in cases.items():
        with test.subTest(path=name):
            test.base = test.git("rev-parse", "HEAD").strip()
            (test.root / name).write_text(content, encoding="utf-8")
            test.commit()
            # Simulate a selection regression for a changed, registered config.
            selection = mock.patch.object(tlc, "select_configs", return_value=[]) if name.endswith(".cfg") else nullcontext()
            with selection:
                for mode, args in (("check", ()), ("coverage", ("--aggregate-reports", str(reports)))):
                    with test.subTest(mode=mode):
                        rc, out, err, checked = test.run_main(*args)
                        test.assertEqual(rc, 1)
                        test.assertIn("FAIL NO_TARGETS:", err)
                        test.assertNotRegex(out + err, r"(?m)^NO_TARGETS")
                        checked.assert_not_called()


def assert_empty_full_fallback(test) -> None:
    for path in test.root.glob("*.cfg"):
        path.unlink()
    test.expected.unlink()
    test.other_expected.unlink()
    rc, out, err, checked = test.run_main()
    test.assertEqual(rc, 1)
    test.assertIn("FULL_FALLBACK", err)
    test.assertIn("FAIL NO_TARGETS:", err)
    test.assertNotRegex(out + err, r"(?m)^NO_TARGETS")
    checked.assert_not_called()


def assert_partial_report(test, tlc, report, check) -> None:
    calls = []
    original_problems = tlc.Result.problems

    def problems(result):
        calls.append(result.cfg)
        return original_problems(result)

    with mock.patch.object(tlc.Result, "problems", problems):
        try:
            test.run_main("--jobs", "3", "--report-json", str(report), checked=check)
        except KeyboardInterrupt:
            snapshot = json.loads(report.read_text())
            test.assertEqual([row["cfg"] for row in snapshot["results"]], ["M0001.cfg", "M0002.cfg"])
            test.assertEqual(snapshot["pending"], ["M0000.cfg"])
            test.assertEqual(snapshot["problems"], ["M0001.cfg: New: newly broken (not in expectations)"])
            test.assertEqual(Counter(calls), {"M0001.cfg": 1, "M0002.cfg": 1})
            raise


def run_expected_batch(test, tlc):
    added = test.other_expected.with_name("Moved N.tsv")
    test.other_expected.rename(added)
    test.commit()
    with mock.patch.object(tlc.subprocess, "run", wraps=tlc.subprocess.run) as run, \
            mock.patch.object(tlc, "select_configs", wraps=tlc.select_configs) as select:
        result = test.run_main()
    select.assert_called_once()
    paths, previous = select.call_args.args[2:]
    changes = (test.expected, test.other_expected, added)
    test.assertCountEqual(paths, [path.relative_to(test.repo).as_posix() for path in changes])
    test.assertEqual(list(previous.items()), [("M.cfg", "M.cfg\tM\t-"), ("N.cfg", "N.cfg\tN\t-")])
    reads = [call.args[0][3:] for call in run.call_args_list if call.args[0][3] in ("show", "cat-file")]
    test.assertEqual(reads, [["cat-file", "--batch"]])
    return result

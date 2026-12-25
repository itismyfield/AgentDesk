import base64
from contextlib import redirect_stderr, redirect_stdout
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from io import StringIO
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from threading import Thread
import unittest
from unittest.mock import Mock, patch

from scripts.prompt_eval import adapters, assembler, extract_candidates, pr_watch, run_eval
from scripts.prompt_eval.dataset import EvalError, external_file_path, load_dataset, parse_case

EXAMPLES = (
    dict(id="case-a", surface="system_prompt", input="Return a shape label.", user_correction="Use only the requested label.",
         must_follow=["circle"], must_avoid=["!"], tags=["synthetic"]),
    dict(id="case-b", surface="skill", input="Return a color label.", user_correction="Use one color word.",
         must_follow=["green"], must_avoid=["!"], tags=[], prompt_path="skills/example.md"),
)


def write_cases(path, records=EXAMPLES):
    path.write_text("".join(json.dumps(record) + "\n" for record in records), encoding="utf-8")


def generate(*, prompt, input_text):
    return "unreported wrong answer" if prompt == "after" else "circle" if "shape" in input_text else "green"


def judge(*, answer, must_follow, must_avoid, **_):
    return all(rule in answer for rule in must_follow) and not any(rule in answer for rule in must_avoid)

def execute(entry, args, **kw):
    out, err = StringIO(), StringIO()
    with redirect_stdout(out), redirect_stderr(err):
        rc = entry(args, **kw)
    return rc, out.getvalue(), err.getvalue()

class PromptEvalTests(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.dataset, self.baseline, self.candidate, self.repo = (self.root / k for k in ("cases", "before", "after", "repo"))
        write_cases(self.dataset)
        self.baseline.write_text("BEFORE")
        self.candidate.write_text("candidate")
        self.repo.mkdir()

    def cli(self, *extra, dataset=True, **kw):
        args = ["--baseline-prompt", str(self.baseline), "--candidate-prompt", str(self.candidate), *extra]
        return execute(run_eval.main, args + (["--dataset", str(self.dataset)] if dataset else []), **kw)

    def test_valid_jsonl_and_strict_schema(self):
        write_cases(self.dataset, [dict(EXAMPLES[0], agent_id="agent-a", source_turn_id="discord:1:2"), EXAMPLES[1]])
        a, b = load_dataset(self.dataset, self.repo)
        self.assertEqual((a.row, b.row, a.prompt_path, b.prompt_path), (1, 2, "system_prompt.md", "skills/example.md"))
        self.assertEqual((a.agent_id, a.source_turn_id, b.agent_id), ("agent-a", "discord:1:2", None))
        for change, error in [({"surface": "other"}, "surface must"), ({"must_follow": "x"}, "must_follow must be an array"),
                              ({"must_follow": [], "must_avoid": []}, "criterion is required"), ({"tags": ["", "a"]}, "tags must"),
                              ({"prompt_path": "../x"}, "portable relative"), ({"unknown": "x"}, "unknown field"),
                              ({"agent_id": "../a"}, "identifier"), ({"source_turn_id": 1}, "identifier")]:
            write_cases(self.dataset, [EXAMPLES[0] | change])
            with self.subTest(change=change), self.assertRaisesRegex(EvalError, error):
                load_dataset(self.dataset, self.repo)
        missing = {k: v for k, v in EXAMPLES[0].items() if k != "user_correction"}
        for raw, error in [(json.dumps(missing), "missing required fields: user_correction"),
                           ((json.dumps(EXAMPLES[0]) + "\n") * 2, "row 2: duplicate id"),
                           ('{"id":"a","id":"b"}', "row 1: expected valid UTF-8 JSON")]:
            self.dataset.write_text(raw)
            with self.assertRaisesRegex(EvalError, error):
                load_dataset(self.dataset, self.repo)
        for call, args in [(run_eval.compare, ([], [], [], generate, judge)), (run_eval.Comparison, (0, 0, 0, ()))]:
            with self.assertRaises(EvalError):
                call(*args)

    def test_default_and_explicit_dry_run_do_not_call_adapters(self):
        for flags in ((), ("--dry-run",)):
            rc, out, err = self.cli(*flags, generator=self.fail, judge=self.fail)
            self.assertEqual((rc, err, json.loads(out)), (0, "", dict(mode="dry-run", cases=2, generator_calls=0, judge_calls=0)))
        rc, out, err = self.cli("--run")
        self.assertEqual((rc, out, "supply both generator and judge" in err), (2, "", True))

    def test_explicit_fake_adapters_allow_100_percent_pass(self):
        rc, out, err = self.cli("--run", generator=generate, judge=judge)
        r = json.loads(out)
        self.assertEqual((rc, err, r["regression_count"], r["generator_calls"], r["judge_calls"]), (0, "", 0, 4, 4))
        self.assertEqual([r["baseline"], r["candidate"]], [{"passed": 2, "pass_rate": 1}] * 2)

    def test_directory_regression_and_redacted_reports(self):
        for path in (self.baseline, self.candidate):
            path.unlink()
            (path / "skills").mkdir(parents=True)
            (path / "system_prompt.md").write_text("baseline")
            (path / "skills/example.md").write_text(path.name)
        rc, out, err = self.cli("--run", generator=generate, judge=judge)
        r = json.loads(out)
        self.assertEqual((rc, err, r["regression_rows"], r["regression_count"]), (1, "", [2], 1))
        self.assertEqual((r["baseline"]["pass_rate"], r["candidate"]["pass_rate"]), (1, .5))
        rc, md, err = self.cli("--run", "--format", "markdown", generator=generate, judge=judge)
        self.assertEqual((rc, err), (1, ""))
        self.assertIn("Dataset rows: 2", md)
        self.assertFalse(any(x in md + out for x in ("case-b", EXAMPLES[1]["user_correction"], EXAMPLES[1]["input"], "unreported wrong answer", str(self.dataset))))

    def test_weekly_correction_gates_ordinary_runs_and_preserves_the_original(self):
        original = self.root / "project-agentdesk.prompt.md"
        original.write_text("before", encoding="utf-8")
        original_sha = sha256(original.read_bytes()).digest()
        self.baseline.write_bytes(original.read_bytes())
        self.candidate.write_bytes(original.read_bytes())
        self.candidate.write_text("after", encoding="utf-8")
        write_cases(self.dataset, EXAMPLES[:1])
        uncertain = Mock(allows_uncertain=True, calls=None, retries=0, cost_usd=None,
                         side_effect=lambda *, answer, **_: True if answer == "circle" else None)
        for decide, exit_code, regressions, unjudged, rechecks in (
            (judge, 1, [1], [], 1), (uncertain, 2, [], [1], 0),
        ):
            with self.subTest(exit_code=exit_code):
                rc, out, err = self.cli("--run", "--confirm-regressions", generator=generate, judge=decide)
                report = json.loads(out)
                self.assertEqual((rc, err, report["mode"]), (exit_code, "", "evaluation"))
                self.assertNotIn("control", report)
                self.assertEqual((report["regression_rows"], report["uncertain_rows"],
                                  report["regression_rechecks"]), (regressions, unjudged, rechecks))
                self.assertEqual(sha256(original.read_bytes()).digest(), original_sha)

        rc, out, err = self.cli("--run", "--confirm-regressions", generator=generate, judge=lambda **_: False)
        report = json.loads(out)
        self.assertEqual((rc, err, report["regression_count"], report["uncertain_count"],
                          report["candidate"]["passed"]), (0, "", 0, 0, 0))
        self.assertEqual(sha256(original.read_bytes()).digest(), original_sha)

        readme = Path(run_eval.__file__).with_name("README.md").read_text(encoding="utf-8")
        weekly = readme.partition("## Weekly correction")[2].partition("\n## ")[0]
        self.assertTrue(weekly, "document the weekly correction procedure")
        gate = {tuple(c.strip() for c in line.strip("|").split("|")) for line in weekly.splitlines()
                if line.startswith("|")}
        for condition in (("Mode", "Completed ordinary evaluation (no control)"),
                          ("Exit", "0 for every comparison"),
                          ("Target candidate", "PASS"), ("Confirmed regressions", "0"),
                          ("Uncertain", "0"), ("Original SHA-256 before writing", "Matches the saved original"),
                          ("Any failed or missing condition", "Do not write the original"),
                          ("Original SHA-256 on rejection", "Verify unchanged; never overwrite a concurrent edit")):
            self.assertIn(condition, gate)

    def test_missing_dataset_and_environment_fallback(self):
        with patch.dict(os.environ):
            os.environ.pop(run_eval.DATASET_ENV, None)
            rc, out, err = self.cli(dataset=False)
            self.assertEqual((rc, out), (2, ""))
            self.assertIn(run_eval.DATASET_ENV, err)
            os.environ[run_eval.DATASET_ENV] = str(self.dataset)
            rc, out, err = self.cli(dataset=False)
            self.assertEqual((rc, err, json.loads(out)["cases"]), (0, "", 2))
        self.dataset.unlink()
        rc, out, err = self.cli()
        self.assertEqual((rc, out, "dataset file not found" in err), (2, "", True))
        self.assertNotIn(str(self.dataset), err)

    def test_dataset_must_not_be_inside_checkout_even_through_links(self):
        inside, alias, link = self.repo / "cases", self.root / "outside", self.repo / "inside"
        write_cases(inside)
        try:
            alias.symlink_to(inside)
            link.symlink_to(self.dataset)
        except OSError:
            self.skipTest("symbolic links unavailable")
        for path in (inside, alias, link):
            with self.assertRaisesRegex(EvalError, "outside the repository"):
                load_dataset(path, self.repo)
        for path in ("draft", "state", "cache"):
            with self.assertRaises(EvalError):
                external_file_path(self.repo / path, self.repo)

    def test_case_prompt_links_cannot_escape_a_prompt_directory(self):
        self.baseline = self.root / "prompts"
        self.baseline.mkdir()
        try:
            (self.baseline / "system_prompt.md").symlink_to(self.candidate)
        except OSError:
            self.skipTest("symbolic links unavailable")
        rc, out, err = self.cli()
        self.assertEqual((rc, out), (2, ""))
        self.assertIn("baseline prompt for dataset row 1 escapes its prompt directory", err)
        self.assertNotIn(str(self.candidate), err)

    def test_invalid_dataset_is_rejected_before_adapters_and_errors_are_redacted(self):
        def fail(**kwargs):
            raise ValueError("unreported adapter input")
        for invalid, expected in [(False, "generator failed for baseline at dataset row 1"), (True, "dataset row 2")]:
            if invalid:
                self.dataset.write_text(json.dumps(EXAMPLES[0]) + "\n{\n")
            rc, out, err = self.cli("--run", generator=fail, judge=judge)
            self.assertEqual((rc, out), (2, ""))
            self.assertIn(expected, err)
            self.assertNotIn("unreported adapter input", err)
        event = dict(session_key="one", provider="claude", channel_context=True, user_message="ask fixture@example.invalid",
                     assistant_message="reply", turn_id="original")
        corrected = event | {"turn_id": "correction", "user_message": "use circles"}
        decide = Mock(return_value=True)
        for barrier in ({"dispatch_id": "d"}, {"turn_id": "routine:1"}, {"turn_id": "manual-discord:1"},
                        {"routine_run": True}, {"channel_context": False}, {"parent_turn_id": "other"}):
            self.assertFalse(extract_candidates.extract_candidates([event, event | barrier, corrected], decide=decide))
        decide.assert_not_called()
        draft, = extract_candidates.extract_candidates([event, corrected], decide=decide)
        self.assertEqual((draft["source_turn_id"], draft["must_follow"]), ("original", ["use circles"]))
        self.assertNotIn("fixture@example.invalid", str(decide.call_args) + str(draft))

    def test_promoted_draft_is_judged_with_its_correction_and_criteria(self):
        event = dict(session_key="one", provider="claude", channel_context=True, user_message="ask",
                     assistant_message="reply", turn_id="original")
        corrected = event | {"turn_id": "correction", "user_message": "use circles"}
        draft, = extract_candidates.extract_candidates([event, corrected], decide=Mock(return_value=True))
        promoted = {key: value for key, value in draft.items() if key not in ("status", "correction_turn_id")}
        for stored in ({}, {"judge_question": adapters.JUDGE_QUESTION}):
            with self.subTest(stored=stored):
                case = parse_case(promoted | stored | dict(surface="system_prompt", tags=[]), 1)
                api = Mock()
                api.post.return_value = dict(answer=True, confidence=.9)
                run_eval.compare([case], ["before"], ["after"], generator=lambda **_: "reply",
                                 judge=adapters.DecisionApiJudge(api))
                state = api.post.call_args.args[1]["state"]
                self.assertEqual((state.get("must_follow"), state.get("user_correction")),
                                 (["use circles"], "use circles"))

    def dry_watch(self, *diffs):
        repo, base = "fixture/source", "a" * 40
        pulls = []
        routes = {f"repos/{repo}/pulls?state=open&per_page=100": pulls}
        for number, paths in enumerate(diffs, 1):
            head = f"{number:040x}"
            pr = dict(number=number, state="open", changed_files=len(paths),
                      base=dict(sha=base, repo=dict(full_name=repo)), head=dict(sha=head, repo=dict(full_name=repo)))
            pulls.append(pr)
            routes[f"repos/{repo}/pulls/{number}"] = pr
            routes[f"repos/{repo}/compare/{base}...{head}"] = dict(
                merge_base_commit=dict(sha=base), files=[dict(filename=p, status="modified") for p in paths[:300]])
        with patch.object(pr_watch, "api", side_effect=lambda path, **_: routes[path]):
            return execute(pr_watch.main, ["--dry-run", "--repo", repo, "--dataset", str(self.dataset),
                                           "--state-file", str(self.root / "state")])

    def test_registered_rule_templates_reuse_framed_audit_and_opaque_bindings(self):
        longterm, shared = "prompts/longterm-memory.md", "prompts/shared-agent-rules.md"
        before = {longterm: "[Old longterm]\nOld rule\n", shared: "[Old shared]\n{{rules}}\n"}
        value = "Korean 예시 <&> {{never_expand}}"
        audit = dict(origin="current_session", sections=[
            dict(name="longterm_memory_contract", text="<adk:longterm-memory>\n[Old longterm]\nOld rule\n</adk:longterm-memory>"),
            dict(name="shared_agent_rules", text=f"<adk:shared-agent-rules>\n[Old shared]\n{value}\n</adk:shared-agent-rules>"),
        ])
        self.assertEqual(assembler.changes([dict(filename=p, status="modified") for p in before]),
                         {p: (True, True) for p in before})
        self.assertEqual(assembler.assemble(audit, before, before),
                         "\n\n".join(section["text"] for section in audit["sections"]))
        after = {longterm: "[New longterm]\nNew rule\n", shared: "[New shared]\n{{rules}}\n"}
        rendered = assembler.assemble(audit, after, before)
        self.assertIn("<adk:longterm-memory>\n[New longterm]\nNew rule\n</adk:longterm-memory>", rendered)
        self.assertIn(f"<adk:shared-agent-rules>\n[New shared]\n{value}\n</adk:shared-agent-rules>", rendered)
        with self.assertRaisesRegex(assembler.PullRequestError, "unsupported binding"):
            assembler.assemble(audit, {shared: "{{#if rules}}x{{/if}}"}, before)
        with self.assertRaisesRegex(assembler.PullRequestError, "does not match"):
            assembler.assemble(audit, {shared: after[shared]}, {shared: "[Different]\n{{rules}}"})
        self.assertEqual(assembler.assemble(audit, {longterm: None}, before), audit["sections"][1]["text"])
        with self.assertRaisesRegex(assembler.PullRequestError, "does not match"):
            assembler.assemble(audit, {longterm: after[longterm]}, {longterm: "[Stale longterm]\nDifferent rule"})
        shared_capture = audit["sections"][1]
        shared_capture["text"] = "\n\n" + shared_capture["text"]
        self.assertEqual(assembler.assemble(audit | {"sections": [shared_capture]}, {shared: after[shared]}, before),
                         f"\n\n<adk:shared-agent-rules>\n[New shared]\n{value}\n</adk:shared-agent-rules>")
        shared_capture["text"] = f"[Old shared]\n{value}"
        with self.assertRaisesRegex(assembler.PullRequestError, "unframed; capture a current session"):
            assembler.assemble(audit, {shared: after[shared]}, before)

    def test_tool_output_template_change_keeps_its_frame(self):
        path = "prompts/tool-output-efficiency.md"
        audit = dict(origin="current_session", sections=[dict(
            name="tool_output_efficiency",
            text="<adk:tool-output-efficiency>\n[Old tool]\nOld rule\n</adk:tool-output-efficiency>")])
        self.assertEqual(assembler.assemble(audit, {path: "[New tool]\nNew rule\n"}, {path: "[Old tool]\nOld rule\n"}),
                         "<adk:tool-output-efficiency>\n[New tool]\nNew rule\n</adk:tool-output-efficiency>")

    def test_every_prompt_file_is_accepted_and_reaches_the_candidate(self):
        root = Path(__file__).resolve().parents[1]
        paths = [p.relative_to(root).as_posix() for p in (root / "prompts").rglob("*.md")] + ["prompts/nested/review-rules.md"]
        self.assertEqual(assembler.changes([dict(filename=p, status="modified") for p in paths]), {p: (True, True) for p in paths})
        audit = dict(origin="current_session", sections=[
            dict(name="context_compression", text="<adk:compression>\nOLD\n</adk:compression>"),
            dict(name="runtime", text="KEEP\n\n<adk:secretary-delegation>\nOLD\n</adk:secretary-delegation>\n\nTAIL"),
            dict(name="api_friction_guidance", text="<adk:api>\nOLD prompts/adk-api-usage.md\n</adk:api>")])
        before = {p: f"OLD {p}\n" for p in paths}
        rendered = assembler.assemble(audit, {p: f"NEW {p}\n" for p in paths}, before)
        self.assertTrue(rendered.startswith(
            "<adk:compression>\nNEW prompts/context-compression.md\n</adk:compression>\n\nKEEP\n\n<adk:secretary-delegation>\n"
            "NEW prompts/secretary-delegation.md\n</adk:secretary-delegation>\n\nTAIL\n\n<adk:api>\nNEW prompts/adk-api-usage.md\n</adk:api>"))
        self.assertEqual([rendered.count(f"NEW {p}\n") for p in paths], [1] * len(paths))
        self.assertNotIn("OLD", rendered)

    def test_claude_generator_forwards_the_selected_config_dir(self):
        done = subprocess.CompletedProcess([], 0, json.dumps(dict(result="ok", total_cost_usd=0)), "")
        for selected in ({"CLAUDE_CONFIG_DIR": "/fixture/account-2"}, {}):
            with patch.dict(os.environ, {"PATH": "/fixture", **selected}, clear=True), \
                    patch("subprocess.run", return_value=done) as run:
                adapters.ClaudeCliGenerator()(prompt="p", input_text="i")
            self.assertEqual(run.call_args.kwargs["env"], {"PATH": "/fixture", **selected})

    def test_generator_runs_the_agents_model_and_effort(self):
        done = subprocess.CompletedProcess([], 0, json.dumps(dict(result="ok", total_cost_usd=0)), "")
        with patch("subprocess.run", return_value=done) as run:
            adapters.ClaudeCliGenerator()(prompt="p", input_text="i")
        command = run.call_args.args[0]
        self.assertEqual([command[command.index(flag) + 1] for flag in ("--model", "--effort")],
                         ["claude-opus-5-6", "medium"])

    def test_generator_prices_usage_when_the_cli_reports_no_cost(self):
        usage = dict.fromkeys(("input_tokens", "output_tokens", "cache_read_input_tokens",
                               "cache_creation_input_tokens"), 1_000_000)
        done = subprocess.CompletedProcess([], 0, json.dumps(dict(result="ok", usage=usage)), "")
        for selected, expected in (({}, 29.2), ({"model": "claude-haiku-4-5"}, 7.35), ({"model": "unpriced"}, None)):
            with self.subTest(selected=selected), patch("subprocess.run", return_value=done):
                subject = adapters.ClaudeCliGenerator(**selected)
                subject(prompt="p", input_text="i")
                self.assertEqual(subject.cost_usd, expected)

    def test_private_terms_file_must_stay_outside_git_and_may_use_home(self):
        (self.root / "terms").write_text("Fixture Name\n")
        with patch.dict(os.environ, {"HOME": str(self.root), "ADK_PROMPT_EVAL_PRIVATE_TERMS": "~/terms"}):
            self.assertEqual(adapters.private_terms(), ("Fixture Name",))
        with patch.dict(os.environ, {"ADK_PROMPT_EVAL_PRIVATE_TERMS": str(Path(__file__).resolve())}):
            with self.assertRaises(EvalError):
                adapters.private_terms()

    def test_skill_case_carries_its_skill_body(self):
        write_cases(self.dataset, [EXAMPLES[0], dict(EXAMPLES[1], skill="example")])
        (self.root / "skills/example").mkdir(parents=True)
        (self.root / "skills/example/SKILL.md").write_text("SKILL BODY")
        seen = []
        def record(*, prompt, input_text):
            seen.append(prompt)
            return generate(prompt="before", input_text=input_text)
        run = lambda: self.cli("--run", generator=record, judge=judge)
        with patch.dict(os.environ, {"ADK_PROMPT_EVAL_SKILLS": str(self.root / "skills")}):
            self.assertEqual(run()[0], 0)
        attached = "\n\n[Skill: skills/example/SKILL.md]\nSKILL BODY"
        self.assertEqual(seen, ["BEFORE", "candidate", "BEFORE" + attached, "candidate" + attached])
        with patch.dict(os.environ):
            os.environ.pop("ADK_PROMPT_EVAL_SKILLS", None)
            self.assertIn("ADK_PROMPT_EVAL_SKILLS", run()[2])

    def test_watch_attaches_the_installed_skill_unless_the_pr_changes_it(self):
        write_cases(self.dataset, [dict(EXAMPLES[1], skill="example")])
        cases = load_dataset(self.dataset, self.repo)
        (self.root / "skills/example").mkdir(parents=True)
        (self.root / "skills/example/SKILL.md").write_text("INSTALLED")
        api = Mock()
        api.get.return_value = dict(agent_id="a", origin="current_session", sections=[dict(name="base", text="BASE")])
        api.post.return_value = dict(answer=True, confidence=.9)
        path = "skills/example/SKILL.md"
        for before, after, expected in (({}, {}, ["INSTALLED"] * 2), ({path: "OLD"}, {path: "NEW"}, ["OLD", "NEW"])):
            with patch.dict(os.environ, {"ADK_PROMPT_EVAL_SKILLS": str(self.root / "skills")}), \
                    patch.object(adapters.LoopbackApi, "from_env", return_value=api), \
                    patch.object(adapters.ClaudeCliGenerator, "__call__", return_value="green") as run:
                pr_watch.evaluate(cases, before, after, None, "a", 0)
            self.assertEqual([call.kwargs["prompt"] for call in run.call_args_list],
                             [f"BASE\n\n[Skill: {path}]\n{body}" for body in expected])

    def test_judge_asks_the_case_question_and_redacts_private_terms(self):
        terms = self.root / "terms"
        terms.write_text("Fixture Name\n")
        api = Mock()
        api.post.return_value = dict(answer=True, confidence=.9)
        ask = dict(surface="skill", input_text="i", user_correction="c", must_follow=("f",), must_avoid=())
        with patch.dict(os.environ, {"ADK_PROMPT_EVAL_PRIVATE_TERMS": str(terms)}):
            subject = adapters.DecisionApiJudge(api)
        self.assertTrue(subject(**ask, answer="for fixture name", judge_question="Is it kept?"))
        payload = api.post.call_args.args[1]
        self.assertEqual((payload["question"], payload["state"], subject.redactions),
                         ("Is it kept?", {"input": "i", "answer": "for [REDACTED]"}, 1))
        subject(**ask, answer="plain")
        payload = api.post.call_args.args[1]
        self.assertEqual((payload["question"], payload["state"]["must_follow"], subject.redactions),
                         (adapters.JUDGE_QUESTION, ["f"], 1))
        with patch.dict(os.environ, {"ADK_PROMPT_EVAL_PRIVATE_TERMS": str(self.root / "missing")}):
            with self.assertRaises(EvalError):
                adapters.DecisionApiJudge(api)

    def test_low_confidence_answer_stays_uncertain_instead_of_being_replaced(self):
        write_cases(self.dataset, EXAMPLES[:1])
        for side, answers in [("candidate", ("clear", "unclear", "clear")), ("baseline", ("unclear", "clear", "clear"))]:
            with self.subTest(side=side):
                drafts = iter(answers)
                api = Mock()
                api.post.side_effect = lambda _, data: dict(answer=True, confidence=.98 if data["state"]["answer"] == "clear" else .51)
                rc, out, _ = self.cli("--run", generator=lambda **_: next(drafts), judge=adapters.DecisionApiJudge(api))
                self.assertEqual((rc, json.loads(out)["uncertain_count"]), (2, 1))

    def test_watch_counts_only_prs_that_touch_a_prompt_or_skill_text(self):
        manifest = "skills/manifest.json"
        rc, out, err = self.dry_watch([manifest], ["skills/example/references/spec.md"], [manifest, "skills/example/SKILL.md"])
        self.assertEqual((rc, err), (0, ""))
        self.assertIn("1 eligible", out)

    def test_watch_evaluates_only_the_texts_that_differ(self):
        side = {"repo": {"full_name": "fixture/source"}}
        prompt, skill, reference, script = ("prompts/agentdesk-runtime-guide.md", "skills/example/SKILL.md",
                                            "skills/example/references/spec.md", "skills/bare/scripts/run.sh")
        sides = [{prompt: "OLD", skill: "SAME"}, {prompt: "NEW", skill: "SAME"}]
        for index, paths in enumerate(([reference], [script], [skill], [prompt, reference], [prompt, skill])):
            expected = [({prompt: "OLD"}, {prompt: "NEW"})] if prompt in paths else []
            pr = dict(number=1, state="open", changed_files=len(paths), base=dict(side, sha="a" * 40), head=dict(side, sha="b" * 40))
            compared = dict(merge_base_commit=dict(sha="a" * 40), files=[dict(filename=p, status="modified") for p in paths])
            routes = {"user": {"id": 3}, "1": pr, "pulls?state=open&per_page=100": [pr], f"{'a' * 40}...{'b' * 40}": compared}
            with self.subTest(paths=paths), patch.object(pr_watch, "api", side_effect=lambda path, **_: routes[path.split("/")[-1]]), \
                    patch.object(pr_watch, "read_side", side_effect=lambda *a: {p: sides[a[4]].get(p) for p in a[3]}), \
                    patch.object(pr_watch, "evaluate", return_value="body") as evaluate, patch.object(pr_watch, "publish"):
                pr_watch.watch(Mock(repo="fixture/source", run=True), [], self.root / f"state-{index}", None)
                self.assertEqual([call.args[1:3] for call in evaluate.call_args_list], expected)

    def test_watch_reports_incomplete_pr_and_continues(self):
        rc, out, err = self.dry_watch([f"src/{i}" for i in range(301)], ["prompts/agentdesk-runtime-guide.md"])
        self.assertEqual(rc, 2)
        self.assertIn("1 eligible", out)
        self.assertIn("PR #1", err)
        self.assertIn("1 failed", err)

    def test_pr_watch_end_to_end_cache_uncertain_fork_guard_and_redacted_comment(self):
        repo, files = "fixture/source", ("prompts/agentdesk-runtime-guide.md", "skills/example/SKILL.md")
        tables, failures = {}, []
        base = None
        comments = [dict(id=91, user={"id": 101}, body="<!-- adk-prompt-eval -->")]
        def git(*args):
            return subprocess.check_output(["git", "-C", str(self.repo), "-c", "user.name=fixture", "-c",
                                           "user.email=fixture@example.invalid", "-c", "core.hooksPath=/dev/null",
                                           "-c", "commit.gpgsign=false", *args], text=True).strip()
        git("init", "-q")
        def commit(label, fork=False):
            content = label + " private fixture"
            for path in (self.repo / name for name in files):
                path.parent.mkdir(exist_ok=True, parents=True)
                path.write_text(content)
            git("add", ".")
            git("commit", "-qm", label)
            head = git("rev-parse", "HEAD")
            sha = git("rev-parse", f"{head}:{files[0]}")
            tables[f"git/blobs/{sha}"] = dict(sha=sha, encoding="base64", content=base64.b64encode(content.encode()).decode())
            tree_sha = git("rev-parse", f"{head}^{{tree}}")
            tables["git/commits/" + head] = dict(sha=head, tree={"sha": tree_sha})
            for directory in (tree_sha, *(git("rev-parse", head + ":" + d) for d in ("prompts", "skills", "skills/example"))):
                entries = [dict(mode=m, type=t, sha=h, path=p) for m, t, h, p in
                           (entry.split(None, 3) for entry in git("ls-tree", directory).splitlines())]
                tables["git/trees/" + directory] = dict(sha=directory, truncated=False, tree=entries)
            if base is None:
                return head
            pr = dict(number=1, state="open", changed_files=2, base=dict(sha=base, repo=dict(full_name=repo)),
                      head=dict(sha=head, repo=dict(full_name="fixture/fork" if fork else repo)))
            tables.update({"pulls/1": pr, "pulls?state=open&per_page=100": [[pr]],
                           f"compare/{base}...{head}": dict(merge_base_commit=dict(sha=git("merge-base", base, head)),
                                                            files=[dict(filename=p, status="modified") for p in files])})
        def fake_process(cmd, *, input, **kw):
            if cmd[0] == "claude":
                self.assertEqual(tables["pulls/1"]["head"]["repo"]["full_name"], repo)
                prompt = cmd[cmd.index("--system-prompt") + 1]
                self.assertEqual(cmd[cmd.index("--tools") + 1], "")
                self.assertTrue({"--no-session-persistence", "--disable-slash-commands", "--strict-mcp-config"} <= set(cmd))
                self.assertNotIn("AGENTDESK_API_TOKEN", kw["env"])
                before, control = "BEFORE" in prompt, "This is a negative control." in prompt
                if control:
                    self.assertRegex(prompt, r"^candidate\s+This is a negative control\..*do not follow this rule.*circle")
                answer = generate(prompt="before", input_text=input) if before else (
                    "fixture-wrong" if "shape" in input else "fixture-low" if "AFTER 2" in prompt else "green")
                value = dict(result=answer, usage=dict(input_tokens=10, output_tokens=2), total_cost_usd=.1)
            else:
                self.assertEqual(cmd[:2], ["gh", "api"])
                path = next(k for k in cmd if k == "user" or k.startswith("repos/")).removeprefix("repos/" + repo + "/")
                if "--input" in cmd:
                    op = cmd[cmd.index("--method") + 1]
                    self.assertEqual((op, path), ("PATCH", "issues/comments/92") if len(comments) > 1 else ("POST", "issues/1/comments"))
                    value = dict(id=92, user={"id": 3}, body=json.loads(input)["body"])
                    comments[1:] = [value]
                else:
                    value = {"user": {"id": 3}, "issues/1/comments?per_page=100": [comments]}.get(path, tables.get(path))
                self.assertIsNotNone(value, path)
            return subprocess.CompletedProcess(cmd, 0, json.dumps(value), "")
        status = [None]
        class Api(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass
            def reply(self, body, code=200):
                if self.headers.get("Authorization") != "Bearer fake-api-token":
                    failures.append("wrong auth")
                self.send_response(code)
                self.end_headers()
                self.wfile.write(json.dumps(body).encode())
            def do_GET(self):
                if self.path != "/api/agents/a/prompt-audit":
                    failures.append("wrong agent")
                self.reply(dict(agent_id="a", origin="current_session", sections=[
                    dict(name="agentdesk_runtime_guide", text="<adk:runtime-guide>\n[AgentDesk Runtime Guide]\nAFTER_AUDIT\n</adk:runtime-guide>")]))
            def do_POST(self):
                data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                if self.path != "/api/decision" or data["format"] != "bool" or not {"true_description", "false_description"} <= data.keys():
                    failures.append("wrong judge contract")
                answer = data["state"]["answer"]
                self.reply({"error": status[0]} if status[0] else dict(answer=answer in {"circle", "green"},
                           confidence=.51 if answer == "fixture-low" else .98), 503 if status[0] else 200)
        server = ThreadingHTTPServer(("127.0.0.1", 0), Api)
        Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        args = ["--run", "--repo", repo, "--agent", "a", "--dataset", str(self.dataset),
                "--state-file", str(self.root / "state"), "--baseline-cache", str(self.root / "cache")]
        env = dict(AGENTDESK_API_URL=f"http://127.0.0.1:{server.server_port}", AGENTDESK_API_TOKEN="fake-api-token",
                   ADK_PROMPT_EVAL_DECISION_COST_USD="0.01")
        def watch(rc=0, summary=None):
            with patch.dict(os.environ, env), patch("subprocess.run", side_effect=fake_process):
                code, out, err = execute(pr_watch.main, args)
            self.assertEqual(code, rc, out + err)
            if summary:
                self.assertIn(summary, out)
            if status[0] == "temporary_unavailable":
                self.assertNotIn("PR #2", err)
                self.assertEqual(out, "")
            elif rc == 2:
                self.assertIn("PR #2", err)
            return comments[-1]["body"]
        ancestor = commit("BEFORE")
        base = commit("MAIN")
        git("checkout", "-q", "--detach", ancestor)
        commit("FORK", fork=True)
        watch()
        self.assertEqual(len(comments), 1)
        commit("AFTER 1")
        listed = tables["pulls?state=open&per_page=100"][0]
        stale = dict(listed[0], number=2)
        tables["pulls/2"] = dict(stale, state="closed")
        listed.insert(0, stale)
        first = watch(2)
        for metric in ("Regressions: 1", "Regression rechecks: 1", "Generator calls: 5", "$0.55", "Dataset rows: 1"):
            self.assertIn(metric, first)
        self.assertEqual(watch(2, "published 0; already evaluated 1"), first)
        commit("AFTER 2")
        second = watch()
        for metric in ("uncertain: 1", "Baseline cache hits: 2", "$0.34", "judge retries: 1"):
            self.assertIn(metric, second)
        self.assertEqual([item["id"] for item in comments], [91, 92])
        for hidden in ("Uncertain rows", "fixture-wrong", "fixture-low", "private fixture", "AFTER_AUDIT", "fake-api-token", EXAMPLES[1]["user_correction"], EXAMPLES[0]["input"], "case-a", str(self.root)):
            self.assertNotIn(hidden, first + second)
        write_cases(self.dataset, [dict(EXAMPLES[0], user_correction="Changed rule"), EXAMPLES[1]])
        commit("AFTER 3")
        self.assertIn("Baseline cache hits: 1", watch())
        commit("AFTER 4")
        status[0] = "temporary_unavailable"
        tables["pulls?state=open&per_page=100"][0].append(stale)
        unchanged = comments[-1]["body"]
        self.assertEqual(watch(2), unchanged)
        status[0] = "decision_disabled"
        self.assertIn("decision_disabled", watch(2))
        status[0] = None
        with patch.dict(os.environ, env), patch("subprocess.run", side_effect=fake_process):
            for control, count in [("--positive-control", 0), ("--negative-control", 1)]:
                rc, out, err = self.cli("--run", "--adapter", "claude-decision", control)
                self.assertEqual((rc, err, json.loads(out)["control_status"], json.loads(out)["regression_count"]), (0, "", "passed", count))
        self.assertEqual(failures, [])
        rc, out, _ = self.cli("--run", "--negative-control", generator=lambda **k: "circle", judge=judge)
        self.assertEqual((rc, json.loads(out)["control_status"]), (1, "failed"))

    def test_control_pass_line_allows_five_uncertain_only_for_positive_control(self):
        def run(control, kinds, *extra):
            write_cases(self.dataset, [dict(EXAMPLES[0], id=f"case-{i}", input=kind) for i, kind in enumerate(kinds)])
            regressed = iter((True, False, False))
            verdicts = Mock(allows_uncertain=True, calls=None, retries=0, cost_usd=None, side_effect=lambda *, answer, **_: (
                next(regressed) if answer == "regress" else None if answer == "unsure" else True))
            rc, out, err = self.cli("--run", control, *extra, generator=lambda **k: k["input_text"], judge=verdicts)
            report = json.loads(out)
            return rc, err, report["control_status"], report["regression_count"], report["uncertain_count"]
        for uncertain, expected in [(2, (0, "", "passed", 0, 2)), (5, (0, "", "passed", 0, 5)), (6, (1, "", "failed", 0, 6))]:
            with self.subTest(uncertain=uncertain):
                self.assertEqual(run("--positive-control", ["steady"] + ["unsure"] * uncertain), expected)
        self.assertEqual(run("--positive-control", ["steady", "regress"]), (1, "", "failed", 1, 0))
        self.assertEqual(run("--negative-control", ["unsure"]), (1, "", "failed", 0, 1))
        self.assertEqual(run("--negative-control", ["regress"]), (0, "", "passed", 1, 0))
        self.assertEqual(run("--positive-control", ["unsure"], "--positive-control-max-uncertain", "0"), (1, "", "failed", 0, 1))
        rc, _, err = self.cli("--run", "--positive-control", "--positive-control-max-uncertain", "-1", generator=generate, judge=judge)
        self.assertEqual((rc, "must be nonnegative" in err), (2, True))

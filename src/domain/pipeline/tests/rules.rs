use super::*;

fn ready_to_review(load: Load) -> Flow {
    let mut flow = Flow::new("code", 0);
    flow.case.spec.skip = vec!["design".to_owned()];
    flow.load = load;
    flow.plan();
    for place in ["implement", "precheck", "pre_devverify", "review"] {
        flow.pass(place);
    }
    flow
}

fn until(flow: Flow, place: &str) -> Flow {
    until_holding(flow, place, "")
}

fn until_holding(mut flow: Flow, place: &str, held: &str) -> Flow {
    for _ in 0..500 {
        flow.plan();
        let (stage, key) = split(place);
        if flow
            .at(stage, key)
            .iter()
            .any(|run| run.open() && run.kind == Kind::Work)
        {
            return flow;
        }
        let open = flow.open();
        let id = open
            .into_iter()
            .find(|id| !flow.run(*id).at(stage, key) && flow.run(*id).stage_id != held)
            .unwrap();
        if flow.run(id).executor == Executor::Decision {
            let options = flow.run(id).input.ask.clone().unwrap().options;
            let choice = options[0].key.clone().unwrap();
            flow.case.choose(id, &choice, None).unwrap();
        } else {
            let report = flow.good(id);
            flow.settle(id, report).unwrap();
        }
    }
    panic!("{place} {:#?}", flow.trace());
}

fn code(settled: Result<bool, Refusal>) -> &'static str {
    settled.unwrap_err().code
}

#[test]
fn a_provider_never_reviews_its_own_commit() {
    let mut flow = ready_to_review(|_, _, by| match &*by.provider {
        "codex" => Ok(0),
        _ => Err("provider_limit"),
    });
    let made = flow.at("implement", "")[0].agent().unwrap();
    assert_eq!(made.provider, "codex");
    let waiting = flow.plan().waiting;
    assert!(
        waiting
            .iter()
            .any(|waiting| waiting.stage == "review" && waiting.reason == "provider_limit")
    );
    assert_eq!(flow.works("review"), 0);

    flow.load = |_, _, _| Ok(0);
    flow.plan();
    let review = flow.only("review");
    assert_eq!(flow.run(review).agent().unwrap().provider, "claude");
}

#[test]
fn incomplete_judgements_are_refused() {
    let mut flow = until(Flow::new("youtube_video", 0), "clip_review[s01]");
    let review = flow.only("clip_review[s01]");
    let findings = |findings: Value| json!({"status": "ok", "criteria": findings});
    let picture = json!({"id": "picture", "pass": true, "reason": "맞다"});
    let missing = findings(json!([picture]));
    assert_eq!(code(flow.settle(review, missing)), "criteria_mismatch");
    let style = json!({"id": "style", "pass": true});
    let twice = findings(json!([picture, picture, style, {"id": "stable", "pass": true}]));
    assert_eq!(code(flow.settle(review, twice)), "criteria_mismatch");
    let words = json!({"status": "failed", "reason": "별로다"});
    assert_eq!(code(flow.settle(review, words)), "criteria_mismatch");
    let typo = json!({"status": "ok", "criterias": []});
    assert_eq!(code(flow.settle(review, typo)), "malformed");
    let silent = findings(json!([picture, style, {"id": "stable", "pass": false}]));
    assert_eq!(code(flow.settle(review, silent)), "reason_missing");
    let one =
        json!({"status": "needs_decision", "question": "어때요?", "options": [{"label": "좋다"}]});
    assert_eq!(
        code(flow.settle(review, one)),
        "options_must_be_two_to_five"
    );
    assert!(flow.run(review).open());
}

fn resubmit(flow: &mut Flow, maker: &str, judge: &str, reason: &str) {
    flow.plan();
    let (again, judged) = (flow.only(maker), flow.works(judge));
    let made = flow.at(maker, "")[0].outputs.clone().unwrap().remove(0);
    let made = made.outputs.into_iter();
    let made: Map<_, _> = made.map(|(name, by)| (name, json!(by.hash))).collect();
    let report = json!({"status": "ok", "outputs": made});
    flow.settle(again, report).unwrap();
    let failures = flow.run(again).failures.iter().flatten();
    let reasons: Vec<_> = failures.flat_map(|by| by.reasons.clone()).collect();
    assert_eq!(flow.run(again).outcome, Some(Outcome::Rejected));
    assert_eq!(reasons, [reason]);
    flow.plan();
    assert_ne!(flow.only(maker), again);
    assert_eq!(flow.works(judge), judged);
}

#[test]
fn the_same_result_after_an_appeal_is_rejected_without_rejudging() {
    let mut flow = until(accepted_clip(), "compose_check");
    flow.miss("compose_check", "clip", &["s01"]);
    flow.choose("compose", "retry");
    resubmit(&mut flow, "compose", "compose_check", "이 단계만 다시");
}

#[test]
fn a_clip_a_person_sent_back_is_never_taken_as_best_again() {
    let mut flow = until(Flow::new("youtube_video", 0), "clip[s02]");
    flow.case.cap_usd = Some(1000.0);
    let made = flow.only("clip[s02]");
    let report = flow.good(made);
    flow.settle(made, report.clone()).unwrap();
    let mut flow = until(flow, "approve");
    flow.choose("approve", "rework");
    flow.case.redo("clip", "s02", "손을 고친다").unwrap();
    for _ in 0..2 {
        flow.plan();
        let again = flow.only("clip[s02]");
        flow.settle(again, report.clone()).unwrap();
    }
    flow.plan();
    let trace = flow.trace();
    let mut clips = flow.at("clip", "s02").into_iter();
    assert!(!clips.any(Run::accepted), "{trace:#?}");
    assert_eq!(flow.asks("clip"), 1, "{trace:#?}");
}

#[test]
fn a_late_result_never_touches_the_new_round() {
    let mut flow = until(Flow::new("code", 0), "ci");
    let ci = flow.only("ci");
    flow.case.redo("implement", "", "다시").unwrap();
    flow.plan();
    for _ in 0..200 {
        let Some(other) = flow.open().into_iter().find(|id| *id != ci) else {
            break;
        };
        let report = flow.good(other);
        flow.settle(other, report).unwrap();
        flow.plan();
    }
    let late = flow.bad(ci, "default", &[]);
    assert_eq!(flow.settle(ci, late.clone()), Ok(true));
    assert_eq!(flow.run(ci).outcome, Some(Outcome::Superseded));
    assert_eq!(flow.settle(ci, late), Ok(false));
    flow.plan();
    assert_eq!(flow.works("implement"), 2, "{:#?}", flow.trace());
    let made = flow.at("implement", "")[1];
    assert_eq!(made.outcome, Some(Outcome::Passed));
}

#[test]
fn ci_advances_only_on_nonempty_execution_with_no_skipped_required_checks() {
    for (executed, skipped, passed) in [(0, 0, false), (10, 1, false), (1, 0, true)] {
        let mut flow = until(Flow::new("code", 0), "ci");
        let ci = flow.only("ci");
        let mut report = flow.good(ci);
        report["measures"]["tests_executed"] = json!(executed);
        report["measures"]["required_skipped"] = json!(skipped);
        let mut unsupported = report.clone();
        unsupported["measures"]
            .as_object_mut()
            .unwrap()
            .remove("tests_executed");
        assert_eq!(code(flow.settle(ci, unsupported)), "measure_missing");
        assert!(flow.run(ci).open());
        assert_eq!(flow.settle(ci, report), Ok(true));
        assert_eq!(
            flow.run(ci).outcome,
            Some(if passed {
                Outcome::Passed
            } else {
                Outcome::Failed
            }),
            "{executed}/{skipped}"
        );
    }
}

#[test]
fn a_new_commit_behind_the_same_pr_runs_ci_again() {
    let mut flow = ready_to_review(|_, _, _| Ok(0));
    for round in 1..=2 {
        let land = flow.only("land");
        let landed = json!({"status": "ok", "outputs": {"pr": {"pr": 123}}});
        flow.settle(land, landed).unwrap();
        flow.plan();
        assert_eq!(flow.works("ci"), round);
        if round == 1 {
            flow.pass("ci");
            flow.miss("review", "default", &[]);
            for place in ["implement", "precheck", "pre_devverify"] {
                flow.pass(place);
            }
        }
    }
}

#[test]
fn a_run_over_the_cap_stops_paid_stages_only() {
    let mut flow = Flow::new("youtube_video", 0);
    flow.case.paid_cap_usd = Some(3.0);
    let mut flow = until(flow, "clip_check[s01]");
    assert_eq!(flow.asks(BUDGET_STAGE), 0);
    flow.miss("clip_check[s01]", "default", &[]);
    let ask = flow.only(BUDGET_STAGE);
    while flow.plan().status != ItemStatus::NeedsDecision {
        let open = flow.open().into_iter().find(|id| *id != ask).unwrap();
        let report = flow.good(open);
        flow.settle(open, report).unwrap();
    }
    assert_eq!(
        (flow.works("clip[s01]"), flow.works("voice_check[s03]")),
        (1, 1)
    );
    flow.choose(BUDGET_STAGE, "item");
    assert_eq!(flow.case.cap_usd, Some(5.0));
    flow.only("clip[s01]");
}

fn accepted_clip() -> Flow {
    let mut flow = until(Flow::new("youtube_video", 0), "clip[s01]");
    for _ in 0..2 {
        flow.pass("clip[s01]");
        flow.miss("clip_check[s01]", "default", &[]);
    }
    flow
}

#[test]
fn stopping_a_project_settles_each_kind_of_wait() {
    type Wait = fn(&mut Run);
    let waits: [(Wait, Option<Outcome>); 5] = [
        (|run| run.state = State::Reserved, Some(Outcome::NotStarted)),
        (|_| {}, None),
        (
            |run| run.executor = Executor::Decision,
            Some(Outcome::Cancelled),
        ),
        (
            |run| run.check_after = run.started_at,
            Some(Outcome::Cancelled),
        ),
        (
            |run| {
                run.check_after = run.started_at;
                run.resource_held = true;
            },
            None,
        ),
    ];
    for (wait, outcome) in waits {
        for immediate in [false, true] {
            let mut flow = until(Flow::new("code", 0), "deploy");
            let deploy = flow.only("deploy");
            wait(flow.case.runs.last_mut().unwrap());
            let cancel = flow.case.halt(immediate);
            assert_eq!(flow.run(deploy).outcome, outcome);
            assert_eq!(cancel == [deploy], immediate && outcome.is_none());
            assert_eq!(flow.case.halt(true) == [deploy], outcome.is_none());
            flow.plan();
            let again = flow.only("deploy");
            assert_eq!(again == deploy, outcome.is_none());
            assert_eq!(flow.run(again).input_digest, flow.run(deploy).input_digest);
        }
    }
}

fn implementer(flow: &Flow) -> &str {
    &flow.run(flow.only("implement")).agent().unwrap().provider
}

fn withdraw(flow: &mut Flow, stage: &str) {
    let run = flow.run(flow.only(stage)).clone();
    flow.case
        .withdraw(&run, flow.case.now + Duration::minutes(10));
}

fn implementing(level: Option<&str>, load: Load) -> Flow {
    let mut flow = Flow::new("code", 0);
    flow.case.spec.skip = vec!["design".to_owned()];
    flow.case.level = level.map(str::to_owned);
    flow.load = load;
    flow.plan();
    flow
}

fn unstarted() -> Value {
    json!({"status": "pending", "started": false, "check_after_s": 600})
}

#[test]
fn a_model_that_handed_its_work_over_at_its_limit_never_reviews_the_result() {
    let mut flow = implementing(None, |_, _, by| Ok(usize::from(by.provider == "codex")));
    assert_eq!(implementer(&flow), "claude");
    withdraw(&mut flow, "implement");
    flow.plan();
    assert_eq!(implementer(&flow), "codex");
    flow.load = |stage, _, by| match (&*stage.id, &*by.provider) {
        ("review", "antigravity") => Err("provider_paused"),
        _ => Ok(0),
    };
    for place in ["implement", "precheck", "pre_devverify"] {
        flow.pass(place);
    }
    flow.pass("review");
    let waits = |flow: &mut Flow| {
        let waiting = flow.plan().waiting.into_iter();
        let mut waiting = waiting.filter(|by| by.stage == "review");
        waiting.next().map(|by| by.reason)
    };
    assert_eq!(waits(&mut flow), Some("provider_paused"));
    assert_eq!(flow.works("review"), 0);
    let reviewers = flow.case.definition.roles.get_mut("reviewer").unwrap();
    reviewers.retain(|by| by.provider != "antigravity");
    assert_eq!(waits(&mut flow), Some("only_makers_left"));
}

#[test]
fn a_run_that_never_started_does_not_outlive_its_reservation() {
    type Wait = fn(&mut Run);
    let waits: [(Wait, [bool; 2]); 5] = [
        (|run| run.state = State::Reserved, [true, true]),
        (|run| run.check_after = Some(run.reserved_at), [true, true]),
        (|_| {}, [false, true]),
        (
            |run| {
                run.state = State::Unknown;
                run.check_after = Some(run.reserved_at);
            },
            [false, true],
        ),
        (
            |run| {
                run.state = State::Started;
                run.started_at = Some(run.reserved_at);
                run.check_after = run.started_at;
            },
            [false, false],
        ),
    ];
    for (wait, closed) in waits {
        let mut flow = until(Flow::new("code", 0), "deploy");
        let deploy = flow.only("deploy");
        let run = flow.case.runs.last_mut().unwrap();
        (run.state, run.started_at) = (State::Consumed, None);
        wait(run);
        flow.case.release(|_| false);
        assert_eq!(flow.run(deploy).ended(Outcome::NotStarted), closed[0]);
        flow.settle(deploy, unstarted()).unwrap();
        assert_eq!(flow.run(deploy).ended(Outcome::NotStarted), closed[1]);
    }
}

#[test]
fn only_the_owner_reserves_a_stage() {
    let mut case = Flow::new("code", 0).case;
    let owners = BTreeMap::from([("design".to_owned(), Owner::Coord)]);
    let server = Desk {
        owner: Owner::Server,
        owners: &owners,
        only: None,
        seat: true,
        files_available: true,
        load: &|_, _, _| Ok(0),
    };
    let plan = case.plan(&server);
    assert_eq!(plan.shadow, [("design".to_owned(), String::new())]);
    assert!(plan.reserved.is_empty());
    let coord = Desk {
        owner: Owner::Coord,
        only: Some(("design", "")),
        ..server
    };
    let design = case.plan(&coord).reserved;
    assert_eq!((design.len(), case.runs[0].owner), (1, Owner::Coord));
    case.release(|run| run.id == design[0]);
    assert!(case.runs[0].open());
    case.release(|_| false);
    assert!(case.runs[0].ended(Outcome::NotStarted));
}

fn ask_dead_hold(flow: &mut Flow) -> Uuid {
    let question = "선행이 취소됐습니다".to_owned();
    let id = flow.case.ask_next(question).unwrap();
    let asked = flow.case.runs.iter_mut().find(|run| run.id == id).unwrap();
    asked.evidence["waiting_condition"] = json!(true);
    flow.plan();
    id
}

#[test]
fn a_dead_hold_question_does_not_outlive_its_stage() {
    for cancelled in [false, true] {
        let mut flow = Flow::new("code", 0);
        let id = ask_dead_hold(&mut flow);
        assert_eq!(flow.only("design"), id);
        if cancelled {
            flow.case.halt(false);
        }
        flow.case.spec.skip = vec!["design".to_owned()];
        flow.plan();
        assert!(!flow.run(id).open());
        flow.only("implement");
    }
}

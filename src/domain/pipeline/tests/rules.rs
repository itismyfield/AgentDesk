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
fn a_provider_never_reviews_its_own_commit_even_from_another_host() {
    let mut flow = ready_to_review(|_, _, by| match &*by.provider {
        "codex" => Ok(0),
        _ => Err("provider_limit"),
    });
    let made = flow.at("implement", "")[0].executor.clone();
    let Executor::Agent(made) = made else {
        panic!("{made:?}")
    };
    assert_eq!(
        (made.lane.as_deref(), &*made.provider),
        (Some("lane_wsl"), "codex")
    );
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
    let Executor::Agent(reviewer) = &flow.run(review).executor else {
        panic!()
    };
    assert_eq!(
        (reviewer.lane.as_deref(), &*reviewer.provider),
        (Some("lane_mac"), "claude")
    );
}

#[test]
fn a_thread_that_would_repair_the_code_may_not_verify_it() {
    let mut source = yaml(FLOWS[0].2);
    let thread = |provider: &str| json!({"agent": "project-agentdesk", "provider": provider});
    source["roles"]["implementer"] = json!([thread("claude")]);
    source["roles"]["verifier"] = json!([thread("claude"), thread("codex")]);
    let flow = until(Flow::of(source, "agentdesk", 0), "verify");
    let verifier = flow.run(flow.only("verify")).agent().unwrap();
    let verifier = (verifier.agent.as_deref(), &*verifier.provider);
    assert_eq!(verifier, (Some("project-agentdesk"), "codex"));
}

#[test]
fn a_check_that_must_wait_resumes_the_same_run() {
    let mut flow = until(Flow::new("code", 0), "verify");
    let verify = flow.only("verify");
    let report = json!({"status": "pending", "check_after_s": 86_400, "reason": "하루를 본다"});
    assert_eq!(flow.settle(verify, report), Ok(true));
    assert_eq!(
        flow.run(verify).check_after,
        Some(flow.case.now + Duration::days(1))
    );
    flow.plan();
    assert_eq!(flow.only("verify"), verify);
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

#[test]
fn a_failure_names_only_scenes_the_judge_saw() {
    let mut flow = until(Flow::new("youtube_video", 0), "compose_check");
    let check = flow.only("compose_check");
    for keys in [vec![], vec!["s09"], vec!["s01", "s09"]] {
        let report = flow.bad(check, "clip", &keys);
        let refusal = flow.settle(check, report).unwrap_err();
        assert_eq!(refusal, Refusal::new("keys_invalid", "s01, s02, s03"));
    }
    let report = flow.bad(check, "default", &["s01"]);
    assert_eq!(code(flow.settle(check, report)), "keys_invalid");
    let report = flow.bad(check, "music", &[]);
    assert_eq!(code(flow.settle(check, report)), "class_unknown");
    assert!(flow.run(check).open());
}

#[test]
fn every_reason_of_a_judge_reaches_the_maker_in_one_round() {
    let mut flow = ready_to_review(|_, _, _| Ok(0));
    let review = flow.only("review");
    let mut report = flow.bad(review, "default", &[]);
    report["failures"] = json!([{"reasons": ["잠금이 없다"]}, {"reasons": ["시험이 없다"]}]);
    flow.settle(review, report).unwrap();
    for _ in 0..2 {
        flow.plan();
        let failures = flow.at("implement", "")[0].failures.iter().flatten();
        let reasons: Vec<_> = failures.flat_map(|failure| &failure.reasons).collect();
        assert_eq!(reasons, ["잠금이 없다", "시험이 없다"]);
    }
    flow.only("implement");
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
fn the_same_result_after_a_redo_fails_without_a_judge() {
    let mut flow = until(Flow::new("code", 0), "deploy");
    flow.case.redo("implement", "", "이름이 틀렸다").unwrap();
    resubmit(&mut flow, "implement", "precheck", "이름이 틀렸다");
}

#[test]
fn same_commit_after_triage_return_to_is_rejected_without_rejudging() {
    let (mut flow, deploy, triage) = stuck_at_deploy();
    let mut back = json!({"status": "ok", "pick": "return_to", "stage": "implement"});
    back["reason"] = json!("배포할 수 없다");
    flow.settle(triage, back).unwrap();
    let ended = flow.case.end(deploy, Outcome::Cancelled, "되돌림");
    assert_eq!(ended, Ok(true));
    resubmit(&mut flow, "implement", "precheck", "배포할 수 없다");
}

#[test]
fn the_same_result_after_an_appeal_is_rejected_without_rejudging() {
    let mut flow = until(accepted_clip(), "compose_check");
    flow.miss("compose_check", "clip", &["s01"]);
    flow.choose("compose", "retry");
    resubmit(&mut flow, "compose", "compose_check", "이 단계만 다시");
}

#[test]
fn a_clip_starts_beside_its_voice_and_survives_its_failure() {
    let mut flow = until_holding(Flow::new("youtube_video", 0), "clip[s01]", "voice");
    let clip = flow.only("clip[s01]");
    flow.pass("voice[s01]");
    flow.miss("voice_check[s01]", "default", &[]);
    assert!(flow.run(clip).open());
    let mut flow = until_holding(flow, "clip_review[s03]", "voice");
    flow.pass("clip_review[s03]");
    assert_eq!(flow.works("compose"), 0);
    assert_eq!(flow.drive(|_, _| None), ItemStatus::Done);
    let works = ["clip[s01]", "voice[s01]", "voice[s02]", "compose"].map(|by| flow.works(by));
    assert_eq!(works, [1, 2, 1, 1], "{:#?}", flow.trace());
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
fn a_clip_revoked_by_remake_is_never_taken_as_best_again() {
    let mut flow = until(Flow::new("youtube_video", 0), "clip[s01]");
    flow.case.cap_usd = Some(1000.0);
    let first = flow.only("clip[s01]");
    let report = flow.good(first);
    flow.settle(first, report.clone()).unwrap();
    flow.plan();
    flow.miss("clip_check[s01]", "default", &[]);
    let second = flow.only("clip[s01]");
    flow.settle(second, report.clone()).unwrap();
    let mut flow = until(flow, "compose_check");
    let taken = flow.at("clip", "s01").into_iter().any(Run::accepted);
    assert!(taken, "{:#?}", flow.trace());
    flow.miss("compose_check", "clip", &["s01"]);
    flow.choose("compose", "remake");
    for _ in 0..2 {
        let again = flow.only("clip[s01]");
        flow.settle(again, report.clone()).unwrap();
        flow.plan();
    }
    let trace = flow.trace();
    let mut clips = flow.at("clip", "s01").into_iter();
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
fn a_stage_shows_only_a_result_that_still_counts_and_whether_it_began() {
    let mut flow = until(Flow::new("code", 0), "ci");
    let shown = |flow: &Flow, id: &str| {
        let views = flow.case.stages(&flow.case.board());
        let view = views.into_iter().find(|view| view.id == id).unwrap();
        (view.state, view.attempt, view.started)
    };
    assert_eq!(shown(&flow, "precheck"), (json!("passed"), 1, true));
    flow.case.redo("implement", "", "다시").unwrap();
    flow.plan();
    assert_eq!(shown(&flow, "precheck"), (json!("waiting"), 1, true));

    let mut flow = until(Flow::new("code", 0), "ci");
    assert_eq!(shown(&flow, "deploy"), (json!("waiting"), 0, false));
    let ci = flow
        .case
        .runs
        .iter_mut()
        .rfind(|run| run.at("ci", ""))
        .unwrap();
    (ci.state, ci.outcome) = (State::Settled, Some(Outcome::Cancelled));
    (ci.started_at, ci.evidence[TOOL_INTENT]) = (None, json!(false));
    assert_eq!(shown(&flow, "ci"), (json!("cancelled"), 0, false));
    let ci = flow
        .case
        .runs
        .iter_mut()
        .rfind(|run| run.at("ci", ""))
        .unwrap();
    ci.evidence[TOOL_INTENT] = json!(true);
    assert_eq!(shown(&flow, "ci"), (json!("cancelled"), 0, true));
    let ci = flow
        .case
        .runs
        .iter_mut()
        .rfind(|run| run.at("ci", ""))
        .unwrap();
    (ci.state, ci.outcome, ci.executor) = (State::Consumed, None, Executor::Decision);
    assert_eq!(shown(&flow, "ci").0, json!("needs_decision"));
}

#[test]
fn a_new_commit_that_needs_no_deploy_is_verified_again() {
    let mut flow = Flow::new("code", 0);
    let quiet = json!({"status": "ok", "outputs": {"rollout": {"required": false}}});
    let rollout = |flow: &mut Flow, id: Uuid| flow.run(id).at("deploy", "").then(|| quiet.clone());
    assert_eq!(flow.drive(rollout), ItemStatus::Done);
    flow.case.redo("implement", "", "다시").unwrap();
    assert_eq!(flow.drive(rollout), ItemStatus::Done);
    assert_eq!((flow.works("deploy"), flow.works("verify")), (2, 2));
}

fn stuck_at_deploy() -> (Flow, Uuid, Uuid) {
    let mut flow = until(Flow::new("code", 0), "deploy");
    let deploy = flow.only("deploy");
    let slow = json!({"status": "exception", "reason": "두 시간이 지났다"});
    assert_eq!(flow.settle(deploy, slow.clone()), Ok(true));
    flow.plan();
    let watch = flow.run(flow.case.runs.last().unwrap().id).clone();
    assert_eq!(
        (watch.kind, watch.target_run_id),
        (Kind::Triage, Some(deploy))
    );
    assert_eq!(
        watch.agent().unwrap().subject(),
        ("project-agentdesk", "claude")
    );
    assert_eq!(flow.settle(deploy, slow), Ok(true));
    flow.plan();
    let triages = flow.at("deploy", "").into_iter();
    assert_eq!(triages.filter(|run| run.kind == Kind::Triage).count(), 1);
    assert!(flow.run(deploy).open() && flow.run(watch.id).open());
    (flow, deploy, watch.id)
}

fn ask_people(flow: &mut Flow, triage: Uuid) {
    let options = json!([{"label": "다시", "key": "retry"}, {"label": "그대로", "key": "wait"}]);
    let report = json!({"status": "needs_decision", "question": "멈췄나요?", "options": options});
    let runs = flow.case.runs.len();
    assert_eq!(flow.settle(triage, report), Ok(true));
    let asked = flow.run(triage);
    assert_eq!(
        (asked.state, &asked.executor),
        (State::Reserved, &Executor::Decision)
    );
    assert_eq!(asked.input.ask.as_ref().unwrap().options.len(), 2);
    let status = flow.plan().status;
    assert_eq!(
        (status, flow.case.runs.len()),
        (ItemStatus::NeedsDecision, runs)
    );
}

#[test]
fn one_triage_watches_a_stuck_run_and_the_result_closes_it() {
    let (mut flow, deploy, triage) = stuck_at_deploy();
    let failed = json!({"status": "failed", "reason": "모르겠다"});
    assert_eq!(code(flow.settle(triage, failed)), "malformed");
    ask_people(&mut flow, triage);
    let made = json!({"status": "ok", "outputs": {"rollout": {"number": 7}}});
    flow.settle(deploy, made).unwrap();
    assert_eq!(flow.run(triage).outcome, Some(Outcome::Superseded));
    flow.plan();
    assert_eq!(flow.run(deploy).outcome, Some(Outcome::Passed));
    flow.only("verify");
}

#[test]
fn a_retry_from_triage_restarts_the_stuck_run_without_a_round() {
    for people in [false, true] {
        let (mut flow, deploy, triage) = stuck_at_deploy();
        if people {
            ask_people(&mut flow, triage);
            flow.case.choose(triage, "retry", None).unwrap();
        } else {
            let retry = json!({"status": "ok", "pick": "retry_stage", "reason": "멈췄다"});
            flow.settle(triage, retry).unwrap();
        }
        assert_eq!(flow.run(triage).outcome, Some(Outcome::Granted));
        assert_eq!(flow.plan().cancel, [deploy]);
        flow.case
            .end(deploy, Outcome::Cancelled, "멈춘 실행")
            .unwrap();
        flow.plan();
        let again = flow.run(flow.only("deploy"));
        assert_eq!(again.input_digest, flow.run(deploy).input_digest);
        assert_eq!((again.kind, flow.works("deploy")), (Kind::Work, 1));
    }
}

#[test]
fn triage_may_send_the_item_back_to_an_earlier_stage() {
    let back = |stage: &str, key: &str, reason: &str| {
        let place = json!({"stage": stage, "key": key, "reason": reason});
        let mut report = json!({"status": "ok", "pick": "return_to"});
        merge(&mut report, place);
        report
    };
    let (mut flow, deploy, triage) = stuck_at_deploy();
    for (report, refused) in [
        (json!({"status": "ok"}), "choice_unknown"),
        (json!({"status": "ok", "pick": "fix"}), "choice_unknown"),
        (back("implement", "", " "), "choice_unknown"),
        (back("verify", "", "멈췄다"), "nothing_to_redo"),
    ] {
        assert_eq!(code(flow.settle(triage, report)), refused);
    }
    let report = back("implement", "", "배포할 수 없는 변경이다");
    flow.settle(triage, report.clone()).unwrap();
    assert_eq!(flow.plan().cancel, [deploy]);
    assert_eq!((flow.open(), flow.works("implement")), (vec![deploy], 1));
    let ended = flow.case.end(deploy, Outcome::Cancelled, "되돌림");
    assert_eq!(ended, Ok(true));
    flow.plan();
    let made = flow.at("implement", "")[0];
    assert_eq!(made.outcome, Some(Outcome::Rejected));
    let failure = &made.failures.as_ref().unwrap()[0];
    let reason = (failure.from, &*failure.reasons[0]);
    assert_eq!(reason, (Some(triage), "배포할 수 없는 변경이다"));
    assert_eq!(flow.works("implement"), 2);

    let (mut flow, deploy, triage) = stuck_at_deploy();
    let mut runs = flow.case.runs.iter_mut();
    runs.find(|run| run.id == deploy).unwrap().state = State::Reserved;
    flow.settle(triage, report).unwrap();
    assert!(flow.plan().cancel.is_empty() && !flow.run(deploy).open());
    assert_eq!((flow.works("implement"), flow.works("deploy")), (2, 0));

    let mut flow = until(accepted_clip(), "compose");
    flow.case.cap_usd = Some(99.0);
    while flow.run(flow.only("compose")).kind == Kind::Work {
        let compose = flow.only("compose");
        flow.case.end(compose, Outcome::Errored, "죽음").unwrap();
        flow.case.now += Duration::minutes(15);
        flow.plan();
    }
    let triage = flow.only("compose");
    let accepted = back("clip", "s01", "다시 그린다");
    assert_eq!(code(flow.settle(triage, accepted)), "nothing_to_redo");
    flow.settle(triage, back("clip", "s02", "다시 그린다"))
        .unwrap();
    flow.plan();
    assert_eq!((flow.works("clip[s01]"), flow.works("clip[s02]")), (2, 2));
}

#[test]
fn waiting_on_a_stuck_run_leaves_it_alone_until_it_is_stuck_again() {
    let (mut flow, deploy, triage) = stuck_at_deploy();
    ask_people(&mut flow, triage);
    flow.case.choose(triage, "wait", None).unwrap();
    let plan = flow.plan();
    assert!(plan.cancel.is_empty() && plan.reserved.is_empty());
    assert_eq!(flow.open(), [deploy]);
    flow.settle(
        deploy,
        json!({"status": "exception", "reason": "또 멈췄다"}),
    )
    .unwrap();
    assert_eq!(flow.plan().reserved.len(), 1);
}

#[test]
fn errored_triage_does_not_spawn_targetless_triage_after_work_ends() {
    for cancelled in [true, false] {
        let (mut flow, deploy, triage) = stuck_at_deploy();
        flow.case.end(triage, Outcome::Errored, "죽음").unwrap();
        if cancelled {
            flow.case.end(deploy, Outcome::Cancelled, "멈춤").unwrap();
        } else {
            let failed = flow.bad(deploy, "default", &[]);
            flow.settle(deploy, failed).unwrap();
        }
        for _ in 0..2 {
            flow.plan();
            let again = flow.run(flow.only("deploy")).clone();
            assert_eq!((again.kind, again.target_run_id), (Kind::Work, None));
            flow.case.end(again.id, Outcome::Errored, "죽음").unwrap();
        }
    }
}

#[test]
fn people_are_asked_at_once_when_no_agent_may_triage() {
    let mut flow = until(Flow::new("code", 0), "deploy");
    let deploy = flow.only("deploy");
    let slow = json!({"status": "exception", "reason": "두 시간이 지났다"});
    flow.settle(deploy, slow).unwrap();
    flow.load = |_, _, _| Err("provider_limit");
    assert_eq!(flow.plan().waiting[0].reason, "provider_limit");
    flow.load = |_, _, _| Err("judge_not_evaluated");
    assert_eq!(flow.plan().status, ItemStatus::NeedsDecision);
    let watch = flow.case.runs.last().unwrap();
    assert_eq!(
        (watch.kind, watch.target_run_id),
        (Kind::Triage, Some(deploy))
    );
    assert_eq!(watch.executor, Executor::Decision);
}

#[test]
fn a_question_from_an_agent_waits_for_people_and_costs_no_round() {
    let mut flow = until(Flow::new("code", 0), "implement");
    let work = flow.only("implement");
    let options =
        json!([{"label": "새 표", "key": "table"}, {"label": "열 추가", "key": "column"}]);
    let report =
        json!({"status": "needs_decision", "question": "어디에 둘까요?", "options": options});
    flow.settle(work, report).unwrap();
    assert_eq!(flow.run(work).outcome, Some(Outcome::NeedsDecision));
    flow.plan();
    let ask = flow.only("implement");
    assert_eq!(flow.run(ask).kind, Kind::Ask);
    assert_eq!(flow.plan().status, ItemStatus::NeedsDecision);
    assert_eq!(flow.only("implement"), ask);
    flow.case.choose(ask, "column", Some("작게")).unwrap();
    flow.plan();
    let again = flow.only("implement");
    assert_eq!(flow.run(again).kind, Kind::Work);
    let answered = flow.run(ask).verdict.clone().unwrap();
    assert_eq!(
        (answered.choice.as_deref(), answered.comment.as_deref()),
        (Some("column"), Some("작게"))
    );
    let failed = flow
        .at("implement", "")
        .into_iter()
        .flat_map(|run| &run.failures);
    assert_eq!(failed.count(), 0);
}

#[test]
fn stopping_at_a_question_can_be_reopened() {
    let mut flow = until(Flow::new("code", 0), "implement");
    let work = flow.only("implement");
    let options = json!([{"label": "계속", "key": "go"}, {"label": "그만", "key": "stop"}]);
    let report = json!({"status": "needs_decision", "question": "할까요?", "options": options});
    flow.settle(work, report).unwrap();
    flow.plan();
    let first = flow.only("implement");
    flow.case.choose(first, "stop", None).unwrap();
    assert_eq!(flow.plan().status, ItemStatus::Failed);
    assert!(flow.open().is_empty());
    flow.case.reopen().unwrap();
    flow.plan();
    let again = flow.only("implement");
    assert_eq!((flow.run(again).kind, again == first), (Kind::Ask, false));
    let asked = |id| flow.run(id).input.ask.clone();
    assert_eq!(asked(again), asked(first));
    flow.choose("implement", "go");
    assert_eq!(flow.run(flow.only("implement")).kind, Kind::Work);
}

#[test]
fn repeated_errors_go_to_triage_and_a_broken_triage_asks_people() {
    let mut flow = until(Flow::new("code", 0), "close");
    let mut kinds = Vec::new();
    for _ in 0..40 {
        let plan = flow.plan();
        let Some(id) = flow.open().first().copied() else {
            flow.case.now = plan.waiting[0].until.unwrap();
            continue;
        };
        let run = flow.run(id);
        kinds.push((run.kind, run.executor == Executor::Decision));
        if run.executor == Executor::Decision {
            break;
        }
        let ended = flow.case.end(id, Outcome::Errored, "종료 코드 1");
        assert_eq!(ended, Ok(true));
    }
    let work = (Kind::Work, false);
    let watched = (Kind::Triage, false);
    let asked = (Kind::Triage, true);
    let want = [
        work, work, work, work, watched, watched, watched, watched, asked,
    ];
    assert_eq!(kinds, want, "{:#?}", flow.trace());
    flow.choose("close", "retry");
    flow.pass("close");
    assert_eq!(flow.plan().status, ItemStatus::Done);
}

#[test]
fn the_first_paid_stage_asks_whatever_it_costs() {
    let mut flow = until(Flow::new("concept_art", 0), "sheet");
    flow.pass("sheet");
    let ask = flow.only(BUDGET_STAGE);
    let asked = flow.run(ask).input.ask.clone().unwrap();
    let keys: Vec<_> = asked
        .options
        .iter()
        .filter_map(|option| option.key.as_deref())
        .collect();
    assert_eq!(keys, ["item", "project", "stop"]);
    assert_eq!(
        asked.caps,
        BTreeMap::from([("item".to_owned(), 1.0), ("project".to_owned(), 2.0)])
    );
    assert_eq!(flow.works("draw"), 0);
    flow.choose(BUDGET_STAGE, "item");
    assert_eq!(
        (flow.case.cap_usd, flow.case.paid_cap_usd),
        (Some(1.0), None)
    );
    let draw = flow.only("draw");
    assert!((flow.run(draw).estimate_usd.unwrap() - 0.339).abs() < 1e-9);
    let mut report = flow.good(draw);
    report["cost_usd"] = json!(0.5);
    flow.settle(draw, report).unwrap();
    flow.plan();
    assert_eq!((flow.asks(BUDGET_STAGE), flow.case.spent_usd()), (1, 0.5));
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

#[test]
fn unpriceable_stage_asks_even_when_cap_exceeds_budget_usd() {
    for seconds in [Value::Null, json!("8"), json!(0), json!(-8)] {
        let mut flow = Flow::new("youtube_video", 0);
        flow.case.paid_cap_usd = Some(99.0);
        let whole = flow.scenes.clone();
        flow.scenes[0]["seconds"] = seconds;
        let mut flow = until(flow, "storyboard_check");
        flow.pass("storyboard_check");
        flow.choose(BUDGET_STAGE, "retry");
        let ask = flow.only(BUDGET_STAGE);
        assert!(flow.case.runs.iter().all(|run| run.estimate_usd.is_none()));
        flow.case.redo("storyboard", "", "길이가 틀렸다").unwrap();
        flow.scenes = whole;
        flow.plan();
        assert_eq!(flow.run(ask).outcome, Some(Outcome::Superseded));
        assert_eq!(until(flow, "clip[s01]").asks(BUDGET_STAGE), 2);
    }
}

#[test]
fn a_judge_excused_by_people_costs_nothing() {
    let mut flow = accepted_clip();
    let probe = flow.case.tools.get_mut("video_probe").unwrap();
    probe.paid = serde_json::from_value(json!({"usd": 100.0})).unwrap();
    (flow.case.cap_usd, flow.case.paid_cap_usd) = (None, None);
    let checked = ["s02", "s03"].map(|key| flow.works(&format!("clip_check[{key}]")));
    let ask = flow.case.budget(&flow.case.board()).unwrap();
    assert_eq!(checked, [0, 0]);
    assert!((250.0..270.0).contains(&ask.caps["item"]), "{ask:?}");
}

#[test]
fn a_skip_tool_that_turned_paid_is_never_called() {
    let mut flow = until(Flow::new("code", 0), "pre_devverify");
    let skip = flow.case.tools.get_mut("review_skip").unwrap();
    skip.paid = serde_json::from_value(json!({"usd": 1.0})).unwrap();
    flow.pass("pre_devverify");
    assert_eq!(flow.run(flow.only("review")).kind, Kind::Work);
}

#[test]
fn approval_for_the_project_closes_the_question_of_the_other_item() {
    let mut first = until(Flow::new("concept_art", 0), "sheet");
    let mut second = until(Flow::new("concept_art", 0), "sheet");
    for flow in [&mut first, &mut second] {
        flow.pass("sheet");
        flow.only(BUDGET_STAGE);
    }
    first.choose(BUDGET_STAGE, "project");
    assert_eq!(first.case.paid_cap_usd, Some(2.0));
    second.case.paid_cap_usd = first.case.paid_cap_usd;
    let waiting = second.only(BUDGET_STAGE);
    second.plan();
    assert_eq!(second.run(waiting).outcome, Some(Outcome::Superseded));
    second.only("draw");
}

#[test]
fn the_price_question_closes_when_no_paid_stage_is_left() {
    let mut flow = until(Flow::new("concept_art", 0), "inspect");
    flow.case.cap_usd = None;
    flow.miss("inspect", "default", &[]);
    let ask = flow.only(BUDGET_STAGE);
    flow.source["stages"].as_array_mut().unwrap().truncate(1);
    flow.case.definition = Definition::parse(&flow.source).unwrap();
    assert_eq!(flow.plan().status, ItemStatus::Done);
    assert_eq!(flow.run(ask).outcome, Some(Outcome::Superseded));
    assert_eq!(flow.case.choose(ask, "stop", None), Ok(false));
}

#[test]
fn stopping_at_the_price_can_be_reopened() {
    let mut flow = until(Flow::new("concept_art", 0), "sheet");
    flow.pass("sheet");
    let first = flow.only(BUDGET_STAGE);
    flow.case.choose(first, "stop", None).unwrap();
    assert_eq!(flow.plan().status, ItemStatus::Failed);
    assert!(flow.open().is_empty());
    flow.case.reopen().unwrap();
    flow.plan();
    assert_ne!(flow.only(BUDGET_STAGE), first);
    assert_eq!(flow.case.reopen().unwrap_err().code, "nothing_to_reopen");
}

#[test]
fn a_draft_that_misses_the_spec_never_reaches_the_judge() {
    let mut flow = until(Flow::new("concept_art", 0), "inspect");
    let inspect = flow.only("inspect");
    let names = flow.run(inspect).input.candidates.clone();
    assert_eq!(names.len(), 3);
    let report = flow.judged(inspect, |name| name != names[0], json!([]));
    flow.settle(inspect, report).unwrap();
    flow.plan();
    let evaluate = flow.only("evaluate");
    assert_eq!(flow.run(evaluate).input.candidates, names[1..]);
    let mut report = flow.judged(evaluate, |_| true, json!([]));
    report["pick"] = json!(names[0]);
    assert_eq!(
        code(flow.settle(evaluate, report.clone())),
        "pick_needs_passing_candidate_and_reason"
    );
    report["pick"] = json!(names[2]);
    flow.settle(evaluate, report).unwrap();
    flow.plan();
    let register = flow.only("register");
    let drawn = flow
        .run(register)
        .input
        .refs
        .iter()
        .filter(|r| r.stage == "draw");
    let hashes: Vec<_> = drawn.map(|r| r.hash.clone()).collect();
    assert_eq!(hashes.len(), 1);
    assert_eq!(hashes[0][7..15], names[2]);
}

#[test]
fn tightening_tool_judge_invalidates_open_picking_judge() {
    let mut flow = until(Flow::new("concept_art", 0), "evaluate");
    let evaluate = flow.only("evaluate");
    let names = flow.run(evaluate).input.candidates.clone();
    flow.source["stages"][2]["pass"][0]["value"] = json!(4096);
    flow.case.definition = Definition::parse(&flow.source).unwrap();
    flow.plan();
    let inspect = flow.only("inspect");
    let report = flow.judged(inspect, |name| name != names[0], json!([]));
    flow.settle(inspect, report).unwrap();
    assert_eq!(flow.plan().cancel, [evaluate]);
    let ended = flow.case.end(evaluate, Outcome::Cancelled, "합격선 변경");
    assert_eq!(ended, Ok(true));
    flow.plan();
    let again = flow.run(flow.only("evaluate"));
    assert_eq!((names.len(), &*again.input.candidates), (3, &names[1..]));
}

#[test]
fn a_judge_that_repeats_its_own_failure_asks_at_its_own_limit() {
    let mut flow = until(Flow::new("code", 0), "ci");
    for _ in 0..3 {
        flow.miss("ci", "runner", &[]);
    }
    let limit = flow.only("ci");
    assert_eq!((flow.run(limit).kind, flow.works("ci")), (Kind::Limit, 3));
    let options = flow.run(limit).input.ask.clone().unwrap().options;
    let keys: Vec<_> = options.iter().map(|by| by.key.as_deref()).collect();
    assert_eq!(keys, [Some("retry"), Some("stop")]);
    flow.choose("ci", "retry");
    flow.miss("ci", "runner", &[]);
    flow.pass("ci");
    assert_eq!((flow.works("ci"), flow.works("implement")), (5, 1));
}

#[test]
fn the_same_pictures_with_new_previews_are_not_judged_again() {
    let mut flow = until(Flow::new("concept_art", 0), "draw");
    flow.case.cap_usd = Some(9.0);
    for preview in ["c", "d"] {
        let drafts = ["a", "b"].map(|image| {
            let [image, preview] = [image, preview].map(|by| format!("sha256:{}", by.repeat(64)));
            json!({"outputs": {"image": image}, "preview": preview})
        });
        let draw = flow.only("draw");
        let report = json!({"status": "ok", "candidates": drafts});
        flow.settle(draw, report).unwrap();
        flow.plan();
        if preview == "c" {
            flow.miss("inspect", "default", &[]);
        }
    }
    assert_eq!((flow.works("draw"), flow.works("inspect")), (3, 1));
}

#[test]
fn an_earlier_draft_can_be_accepted_after_the_limit() {
    let mut flow = Flow::new("concept_art", 0);
    flow.case.paid_cap_usd = Some(9.0);
    let mut flow = until(flow, "draw");
    let mut first = Vec::new();
    for round in 0..3 {
        flow.pass("draw");
        let inspect = flow.only("inspect");
        if round == 0 {
            first = flow.run(inspect).input.candidates.clone();
        }
        flow.pass("inspect");
        flow.miss("evaluate", "default", &[]);
    }
    let limit = flow.only("draw");
    assert_eq!(flow.run(limit).kind, Kind::Limit);
    let options = flow.run(limit).input.ask.clone().unwrap().options;
    let keys: Vec<_> = options
        .iter()
        .map(|option| option.key.clone().unwrap())
        .collect();
    assert_eq!((keys.len(), &*keys[0], &*keys[4]), (5, "retry", "stop"));
    let oldest = keys
        .iter()
        .find(|key| key.starts_with("accept-1-"))
        .unwrap()
        .clone();
    let name = oldest.trim_start_matches("accept-1-").to_owned();
    assert!(first.contains(&name));
    flow.choose("draw", &oldest);
    let register = flow.only("register");
    let refs = &flow.run(register).input.refs;
    let drawn: Vec<_> = refs.iter().filter(|r| r.stage == "draw").collect();
    assert_eq!((drawn.len(), &drawn[0].hash[7..15]), (1, &*name));
    assert_eq!(flow.at("draw", "")[0].accepted_by, Some(limit));
    assert_eq!(flow.asks("draw"), 1);
}

#[test]
fn a_hash_of_digits_still_makes_a_valid_option() {
    let mut source = yaml(FLOWS[1].2);
    let options = json!([{"key": "redraw", "label": "다시", "result": "fail"}]);
    source["stages"][3]["run"] = json!({"decision": {"ask": "고르세요", "options": options}});
    source["stages"][3]
        .as_object_mut()
        .unwrap()
        .remove("criteria");
    let mut flow = Flow::of(source, "cookingheart", 0);
    flow.case.paid_cap_usd = Some(9.0);
    flow.plan();
    flow.pass("sheet");
    for round in 0..3 {
        let draw = flow.only("draw");
        let drafts = ["12345678", "87654321"].map(|name| {
            let tail = format!("{name}{round}").repeat(8);
            json!({"outputs": {"image": format!("sha256:{}", &tail[..64])}})
        });
        flow.settle(draw, json!({"status": "ok", "candidates": drafts}))
            .unwrap();
        flow.plan();
        flow.pass("inspect");
        let evaluate = flow.only("evaluate");
        let options = flow.run(evaluate).input.ask.clone().unwrap().options;
        assert_eq!(options[0].key.as_deref(), Some("pick-12345678"));
        crate::domain::decision_options::stored_options(&options, false).unwrap();
        flow.choose("evaluate", "redraw");
    }
    let limit = flow.only("draw");
    let options = flow.run(limit).input.ask.clone().unwrap().options;
    let first = options
        .iter()
        .find(|option| option.key.as_deref() == Some("accept-1-12345678"))
        .unwrap();
    assert_eq!(first.label, "1회차 받아들이기");
    crate::domain::decision_options::stored_options(&options, false).unwrap();
}

#[test]
fn every_engine_question_explains_its_choices_without_internal_names() {
    let asked = |flow: &Flow, place: &str| {
        let ask = flow.run(flow.only(place)).input.ask.clone().unwrap();
        (place.to_owned(), ask)
    };
    let mut asks = Vec::new();
    let mut art = until(Flow::new("concept_art", 0), "sheet");
    art.pass("sheet");
    asks.push(asked(&art, BUDGET_STAGE));
    art.case.paid_cap_usd = Some(9.0);
    art.plan();
    for _ in 0..3 {
        art.pass("draw");
        art.pass("inspect");
        art.miss("evaluate", "default", &[]);
    }
    asks.push(asked(&art, "draw"));

    let mut unpriced = Flow::new("youtube_video", 0);
    unpriced.scenes[0]["seconds"] = Value::Null;
    let mut unpriced = until(unpriced, "storyboard_check");
    unpriced.pass("storyboard_check");
    asks.push(asked(&unpriced, BUDGET_STAGE));

    let mut blamed = until(accepted_clip(), "compose_check");
    blamed.miss("compose_check", "clip", &["s01"]);
    asks.push(asked(&blamed, "compose"));

    let mut broken = until(Flow::new("code", 0), "close");
    loop {
        let plan = broken.plan();
        let Some(id) = broken.open().first().copied() else {
            broken.case.now = plan.waiting[0].until.unwrap();
            continue;
        };
        if broken.run(id).executor == Executor::Decision {
            break;
        }
        broken
            .case
            .end(id, Outcome::Errored, "종료 코드 1")
            .unwrap();
    }
    asks.push(asked(&broken, "close"));

    let mut keys = BTreeSet::new();
    for (place, ask) in asks {
        for name in ["default", "draw", "$budget"] {
            assert!(!ask.question.contains(name), "{place}: {}", ask.question);
        }
        for option in ask.options {
            let key = option.key.unwrap();
            assert!(!option.detail.trim().is_empty(), "{place}: {key}");
            keys.insert(key.split("-").next().unwrap().to_owned());
        }
    }
    let every = ["accept", "item", "project", "remake", "retry", "stop"];
    assert_eq!(keys, BTreeSet::from(every.map(str::to_owned)));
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
fn a_judge_blaming_an_accepted_scene_asks_once() {
    for (choice, clips, composes) in [("remake", 3, 2), ("accept", 2, 1)] {
        let mut flow = accepted_clip();
        let status = flow.drive(|flow, id| {
            if nth(flow, id, "compose_check", 1) {
                return Some(flow.bad(id, "clip", &["s01"]));
            }
            let run = flow.run(id);
            if run.at("compose", "") && run.kind == Kind::Limit {
                flow.case.choose(id, choice, None).unwrap();
            }
            None
        });
        assert_eq!(status, ItemStatus::Done, "{:#?}", flow.trace());
        assert_eq!(flow.asks("compose"), 1, "{:#?}", flow.trace());
        assert_eq!(
            (flow.works("clip[s01]"), flow.works("compose")),
            (clips, composes),
            "{:#?}",
            flow.trace()
        );
    }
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

fn implementer(flow: &Flow) -> (String, String) {
    let by = flow.run(flow.only("implement")).agent().unwrap().clone();
    (by.lane.unwrap(), by.provider)
}

fn implementing(level: Option<&str>, load: Load) -> Flow {
    let mut flow = Flow::new("code", 0);
    flow.case.spec.skip = vec!["design".to_owned()];
    flow.case.level = level.map(str::to_owned);
    flow.load = load;
    flow.plan();
    flow
}

fn lane(lane: &str, provider: &str) -> (String, String) {
    (lane.to_owned(), provider.to_owned())
}

fn full_lane() -> Value {
    json!({"status": "pending", "started": false, "check_after_s": 600})
}

#[test]
fn a_top_item_waits_for_its_own_candidates() {
    let flow = implementing(Some("top"), |_, _, by| match by.lane.as_deref() {
        Some("lane_wsl") => Err("lane_full"),
        _ => Ok(0),
    });
    assert_eq!(implementer(&flow), lane("lane_mac", "claude"));
    let mut flow = implementing(Some("top"), |_, _, by| match &*by.provider {
        "claude" => Err("provider_limit"),
        _ => Ok(0),
    });
    let waiting = flow.plan().waiting;
    assert_eq!((waiting.len(), waiting[0].reason), (1, "provider_limit"));
    assert_eq!(flow.works("implement"), 0);

    let mut flow = implementing(Some("top"), |_, _, _| Ok(0));
    for name in ["lane_wsl", "lane_mac"] {
        assert_eq!(implementer(&flow), lane(name, "claude"));
        let full = flow.only("implement");
        flow.case.runs.last_mut().unwrap().started_at = None;
        flow.settle(full, full_lane()).unwrap();
        flow.plan();
    }
    let waiting = flow.plan().waiting;
    assert_eq!((waiting.len(), waiting[0].reason), (1, "lane_full"));
    flow.case.now += Duration::minutes(10);
    flow.plan();
    assert_eq!(implementer(&flow), lane("lane_wsl", "claude"));
}

#[test]
fn repairs_stay_with_the_first_candidate_until_it_errs() {
    let mut flow = implementing(None, |_, _, by| Ok(usize::from(by.provider == "codex")));
    assert_eq!(implementer(&flow), lane("lane_wsl", "claude"));
    flow.load = |_, _, by| Ok(usize::from(by.provider == "claude"));
    flow.pass("implement");
    flow.miss("precheck", "default", &[]);
    assert_eq!(implementer(&flow), lane("lane_wsl", "claude"));
    let repair = flow.only("implement");
    let ended = flow.case.end(repair, Outcome::Errored, "세션이 죽음");
    assert_eq!(ended, Ok(true));
    flow.plan();
    assert_eq!(implementer(&flow), lane("lane_wsl", "codex"));
}

#[test]
fn a_review_out_of_quota_never_goes_to_the_model_that_wrote_the_commit() {
    let mut flow = ready_to_review(|stage, _, by| match (&*stage.id, &*by.provider) {
        ("review", "antigravity") => Err("provider_paused"),
        ("implement", "claude") => Err("lane_full"),
        _ => Ok(0),
    });
    flow.plan();
    let review = flow.only("review");
    assert_eq!(flow.run(review).agent().unwrap().provider, "claude");
    flow.load = |_, _, _| Ok(0);
    let mut limited = full_lane();
    limited["limited"] = json!(true);
    limited["handle"] = json!({"session": "already-started"});
    flow.settle(review, limited.clone()).unwrap();
    assert_eq!(flow.run(review).outcome, Some(Outcome::NotStarted));
    flow.plan();
    let next = flow.only("review");
    assert_eq!(flow.run(next).agent().unwrap().provider, "antigravity");
    flow.settle(next, limited).unwrap();
    let waiting = flow.plan().waiting;
    let waits = |by: &Waiting| (by.stage == "review").then_some(by.reason);
    assert_eq!(waiting.iter().find_map(waits), Some("provider_limited"));
    assert!(flow.at("review", "").iter().all(|run| !run.open()));
}

#[test]
fn a_model_that_handed_its_work_over_at_its_limit_never_reviews_the_result() {
    let mut flow = implementing(None, |_, _, by| Ok(usize::from(by.provider == "codex")));
    assert_eq!(implementer(&flow), lane("lane_wsl", "claude"));
    let mut limited = full_lane();
    limited["limited"] = json!(true);
    limited["handle"] = json!({"session": "already-started"});
    flow.settle(flow.only("implement"), limited).unwrap();
    flow.plan();
    assert_eq!(implementer(&flow), lane("lane_wsl", "codex"));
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
fn a_full_lane_gives_the_work_away_and_a_waiting_tool_gives_up_its_resource() {
    let mut flow = implementing(None, |_, _, by| Ok(usize::from(by.provider == "codex")));
    let first = flow.only("implement");
    flow.case.runs.last_mut().unwrap().started_at = None;
    flow.settle(first, full_lane()).unwrap();
    assert_eq!(flow.run(first).outcome, Some(Outcome::NotStarted));
    flow.plan();
    assert_eq!(implementer(&flow), lane("lane_wsl", "codex"));

    let mut flow = implementing(None, |_, _, by| Ok(usize::from(by.provider == "codex")));
    let running = flow.only("implement");
    let run = flow.case.runs.last_mut().unwrap();
    run.started_at = None;
    (run.resource_held, run.batch_id) = (true, Some(running));
    let handle = json!({"session": "already-started"});
    let mut waiting = full_lane();
    waiting["handle"] = handle.clone();
    flow.settle(running, waiting).unwrap();
    let run = flow.run(running);
    assert!(run.open() && run.state == State::Started && !run.resource_held);
    assert_eq!(run.handle, Some(handle));
    assert!(run.started_at.is_some());
    flow.plan();
    assert_eq!(flow.works("implement"), 1);
    let run = flow.case.runs.last_mut().unwrap();
    run.state = State::Unknown;
    assert!(run.check_after.is_some());
    assert_eq!(flow.case.halt(true), [running]);
    assert!(flow.run(running).open());

    let mut flow = until(Flow::new("code", 0), "deploy");
    let deploy = flow.only("deploy");
    let run = flow.case.runs.last_mut().unwrap();
    assert_eq!(run.resource.as_deref(), Some("release_deploy"));
    (run.resource_held, run.batch_id) = (true, Some(deploy));
    flow.settle(deploy, json!({"status": "pending", "handle": 7}))
        .unwrap();
    assert!(flow.run(deploy).resource_held);
    flow.settle(deploy, full_lane()).unwrap();
    let run = flow.run(deploy);
    assert!(run.open() && !run.resource_held && run.batch_id.is_none());
    assert_eq!(run.handle, Some(json!(7)));
}

#[test]
fn a_run_asked_to_stop_is_looked_at_again_within_a_minute() {
    let mut flow = until(Flow::new("code", 0), "deploy");
    let deploy = flow.only("deploy");
    let resting = json!({"status": "pending", "check_after_s": 3_600});
    for (asked, seconds) in [(Value::Null, 3_600), (json!(true), 60)] {
        flow.case.runs.last_mut().unwrap().evidence["cancel"] = asked;
        flow.settle(deploy, resting.clone()).unwrap();
        let again = flow.run(deploy).check_after.unwrap();
        assert_eq!(again - flow.case.now, Duration::seconds(seconds));
    }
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
        flow.settle(deploy, full_lane()).unwrap();
        assert_eq!(flow.run(deploy).ended(Outcome::NotStarted), closed[1]);
    }
}

#[test]
fn a_repinned_item_redoes_only_what_read_the_change() {
    let mut flow = until(Flow::new("code", 0), "land");
    let land = flow.only("land");
    flow.source["stages"][6]["timeout_min"] = json!(240);
    flow.case.definition = Definition::parse(&flow.source).unwrap();
    assert_eq!(flow.plan().cancel, [land]);
    flow.case
        .end(land, Outcome::Cancelled, "정의가 바뀜")
        .unwrap();
    flow.plan();
    assert_ne!(
        flow.run(flow.only("land")).input_digest,
        flow.run(land).input_digest
    );
    assert_eq!((flow.works("design"), flow.works("implement")), (1, 1));
    flow.case.spec.acceptance[0].text = "더 잘 된다".to_owned();
    flow.plan();
    assert_eq!((flow.works("design"), flow.works("implement")), (2, 1));
}

#[test]
fn a_second_tool_judge_measures_only_what_the_first_passed() {
    let mut source = yaml(FLOWS[1].2);
    let stages = source["stages"].as_array_mut().unwrap();
    let mut similarity = stages[2].clone();
    similarity["id"] = json!("similarity");
    stages.insert(3, similarity);
    let mut flow = until(Flow::of(source, "cookingheart", 0), "inspect");
    let names = flow.run(flow.only("inspect")).input.candidates.clone();
    assert!(flow.at("similarity", "").is_empty());
    for (round, judge) in ["inspect", "similarity"].into_iter().enumerate() {
        let id = flow.only(judge);
        assert_eq!(flow.run(id).input.candidates, names[round..]);
        let report = flow.judged(id, |name| name != names[round], json!([]));
        flow.settle(id, report).unwrap();
        flow.plan();
    }
    let evaluate = flow.run(flow.only("evaluate"));
    assert_eq!(evaluate.input.candidates, names[2..]);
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

#[test]
fn a_dead_hold_question_asked_again_still_stops_parallel_work() {
    let mut source = yaml(FLOWS[0].2);
    source["stages"].as_array_mut().unwrap().push(json!({
        "id": "extra", "name": "별도 작업", "outputs": {"extra": "file"},
        "run": {"agent": "designer", "brief": "따로 한다."}}));
    let mut flow = Flow::of(source, FLOWS[0].1, 0);
    ask_dead_hold(&mut flow);
    flow.case.halt(false);
    for _ in 0..2 {
        flow.plan();
        assert_eq!(flow.open(), [flow.only("design")]);
    }
    flow.choose("design", "go");
    flow.only("extra");
}

#[test]
fn a_later_answer_in_the_same_place_ends_a_cancelled_dead_hold() {
    let mut flow = Flow::new("code", 0);
    ask_dead_hold(&mut flow);
    flow.case.halt(false);
    flow.case.ask_next("이대로 할까요?".to_owned()).unwrap();
    flow.choose("design", "go");
    assert_eq!(flow.run(flow.only("design")).kind, Kind::Work);
}

#[test]
fn a_cancelled_dead_hold_leaves_an_appealed_stage_to_its_appeal() {
    let mut flow = until(accepted_clip(), "compose_check");
    flow.miss("compose_check", "clip", &["s01"]);
    flow.case.halt(false);
    let id = ask_dead_hold(&mut flow);
    assert_eq!(flow.only("compose_check"), id);
    flow.case.halt(false);
    flow.plan();
    assert_eq!(flow.run(flow.only("compose")).kind, Kind::Limit);
}

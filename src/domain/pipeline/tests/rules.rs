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
        _ => Err(WaitReason::ProviderLimited),
    });
    let made = flow.at("implement", "")[0].agent().unwrap();
    assert_eq!(made.provider, "codex");
    let waiting = flow.plan().waiting;
    assert!(
        waiting
            .iter()
            .any(|waiting| waiting.stage == "review"
                && waiting.reason == WaitReason::ProviderLimited)
    );
    assert_eq!(flow.works("review"), 0);

    let checks = std::sync::atomic::AtomicUsize::new(0);
    let pick = |request: PickRequest| {
        assert_eq!(
            (request.role, request.difficulty, request.writer.as_deref()),
            ("review", "상", Some("codex"))
        );
        checks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Some(crate::domain::pipeline::Picked {
            provider: crate::domain::provider::ProviderKind::Codex,
            model: Some("gpt-6.3-astra".to_owned()),
            effort: Some("xhigh".to_owned()),
            reason: None,
        }))
    };
    let desk = Desk {
        only: Some(("review", "")),
        seat: true,
        tools_allowed: true,
        files_available: true,
        repeat: None,
        released: false,
        load: &|_, _, _| Ok(0),
        pick: Some(&pick),
    };
    flow.case.plan(&desk);
    let review = flow.only("review");
    let review_agent = flow.run(review).agent().unwrap();
    assert_eq!(review_agent.provider, "claude");
    assert_eq!(review_agent.model.as_deref(), Some("claude-opus-5-6"));
    assert_eq!(review_agent.effort.as_deref(), Some("high"));
    assert_eq!(
        flow.run(review).evidence["assignment_reason"],
        "배정 규칙은 Codex였지만 만든 회사라서 Claude가 맡았어요"
    );
    let remembered = flow.run(review).clone();
    let mut restored = flow.case.clone();
    restored.plan(&desk);
    assert_eq!(checks.load(std::sync::atomic::Ordering::SeqCst), 1);
    let saved = restored
        .runs
        .iter()
        .find(|run| run.id == remembered.id)
        .unwrap();
    assert!(saved.open());
    assert_eq!(saved.agent(), remembered.agent());
    assert_eq!(
        saved.evidence["assignment_reason"],
        remembered.evidence["assignment_reason"]
    );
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
    let check = flow.only("clip_check[s01]");
    let mut portrait = flow.good(check);
    portrait["measures"]["height_px"] = json!(1920);
    portrait["measures"]["aspect_error"] = json!(16.0 / 9.0 - 9.0 / 16.0);
    flow.settle(check, portrait).unwrap();
    flow.plan();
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
fn a_skip_tool_that_turned_paid_is_never_called() {
    let mut flow = until(Flow::new("code", 0), "pre_devverify");
    let skip = flow.case.tools.get_mut("review_skip").unwrap();
    skip.paid = serde_json::from_value(json!({"usd": 1.0})).unwrap();
    flow.pass("pre_devverify");
    assert_eq!(flow.run(flow.only("review")).kind, Kind::Work);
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
    flow.case.withdraw(
        &run,
        flow.case.now + Duration::minutes(10),
        crate::domain::pipeline::WaitReason::ProviderLimited,
    );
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
    let commit = json!({"name": "a", "preview": null, "outputs": {
        "commit": {"kind": "commit", "hash": "b".repeat(40), "value": null}}});
    let cases = [
        (json!({"cwd": "/tree"}), json!([commit]), true),
        (
            json!({"cwd": "/tree", "merge_conflict": "a.rs"}),
            Value::Null,
            true,
        ),
        (
            json!({"cwd": "/tree", "turn_id": "turn"}),
            Value::Null,
            true,
        ),
        (json!({}), Value::Null, true),
        (json!({"cwd": 1, "turn_id": []}), Value::Null, true),
        (json!({}), Value::Null, false),
    ];
    for (evidence, outputs, began) in cases {
        let mut flow = implementing(None, |_, _, by| Ok(usize::from(by.provider == "codex")));
        assert_eq!(implementer(&flow), "claude");
        let run = flow.case.runs.last_mut().unwrap();
        run.evidence = evidence.clone();
        run.outputs = serde_json::from_value(outputs).unwrap();
        run.started_at = began.then_some(run.reserved_at);
        withdraw(&mut flow, "implement");
        flow.plan();
        assert_eq!(implementer(&flow), "codex");
        flow.load = |stage, _, by| match (&*stage.id, &*by.provider) {
            ("review", "antigravity") => Err(WaitReason::ProviderPaused),
            _ => Ok(0),
        };
        for place in ["implement", "precheck", "pre_devverify"] {
            flow.pass(place);
        }
        flow.pass("review");
        if !began {
            let judge = flow.run(flow.only("review")).agent().unwrap();
            assert_eq!(judge.provider, "claude");
            continue;
        }
        let waits = |flow: &mut Flow| {
            let waiting = flow.plan().waiting.into_iter();
            let mut waiting = waiting.filter(|by| by.stage == "review");
            waiting.next().map(|by| by.reason)
        };
        assert_eq!(
            waits(&mut flow),
            Some(WaitReason::ProviderPaused),
            "{evidence}"
        );
        assert_eq!(flow.works("review"), 0);
        let reviewers = flow.case.definition.roles.get_mut("reviewer").unwrap();
        reviewers.retain(|by| by.provider != "antigravity");
        assert_eq!(waits(&mut flow), Some(WaitReason::OnlyMakersLeft));
    }
}

#[test]
fn only_returns_count_toward_the_third_implementation() {
    let (_, workspace, text) = FLOWS[0];
    let mut source = yaml(text);
    let mut stages = source["stages"].as_array_mut().unwrap().iter_mut();
    let review = stages.find(|stage| stage["id"] == "review").unwrap();
    review["on_fail"] = json!({"default": "implement", "design": "design"});
    let mut flow = Flow::of(source, workspace, 0);
    flow.case.level = Some("high".into());
    let mut flow = until(flow, "implement");
    let returned = |flow: &Flow| flow.run(flow.only("implement")).evidence["returned"].clone();
    let again = |flow: &mut Flow| {
        withdraw(flow, "implement");
        flow.case.now += Duration::minutes(10);
        flow.plan();
        returned(flow)
    };
    assert!(again(&mut flow).is_null());
    flow.pass("implement");
    flow.miss("precheck", "default", &[]);
    assert!(returned(&flow).is_null() && again(&mut flow).is_null());
    for place in ["implement", "precheck", "pre_devverify", "review"] {
        flow.pass(place);
    }
    flow.miss("review", "design", &[]);
    let mut flow = until(flow, "implement");
    let third = returned(&flow);
    assert_eq!(
        (&third["round"], &third["reason"]),
        (&json!(3), &json!("틀렸다"))
    );
    assert_eq!(again(&mut flow), third);
    flow.pass("implement");
    flow.miss("precheck", "default", &[]);
    assert!(returned(&flow).is_null());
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
        flow.settle(deploy, unstarted()).unwrap();
        assert_eq!(flow.run(deploy).ended(Outcome::NotStarted), closed[1]);
    }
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

fn merge_sent_back() -> (Flow, Value) {
    let mut flow = until(Flow::new("code", 0), "land");
    let landed = json!({"status": "ok", "outputs": {"pr": {"pr": 123}}});
    flow.settle(flow.only("land"), landed.clone()).unwrap();
    let mut flow = until(flow, "merge");
    flow.miss("merge", "default", &[]);
    (flow, landed)
}

#[test]
fn the_same_landing_after_a_failed_merge_counts_only_when_a_new_merge_fails() {
    let (mut flow, landed) = merge_sent_back();
    let judged = ["implement", "ci", "devverify"].map(|stage| flow.works(stage));
    for round in 2..=5 {
        flow.settle(flow.only("land"), landed.clone()).unwrap();
        flow.plan();
        let trace = flow.trace();
        assert_eq!(flow.works("merge"), round, "{trace:#?}");
        let back = flow.at("land", "").into_iter();
        let back = back.filter(|run| run.ended(Outcome::Rejected)).count();
        assert_eq!((back, flow.asks("land")), (round - 1, 0), "{trace:#?}");
        flow.miss("merge", "default", &[]);
    }
    let asked = flow.run(flow.only("land"));
    assert_eq!(asked.kind, Kind::Limit, "{:#?}", flow.trace());
    let again = ["implement", "ci", "devverify"].map(|stage| flow.works(stage));
    assert_eq!(again, judged);
}

#[test]
fn redoing_a_failed_tool_stage_runs_that_stage_alone() {
    let (mut flow, landed) = merge_sent_back();
    flow.miss("land", "default", &[]);
    let relanding = flow.only("land");
    flow.case.redo("merge", "", "합치기만 다시").unwrap();
    assert_eq!(flow.plan().cancel, [relanding]);
    flow.only("merge");
    assert_eq!(flow.settle(relanding, landed.clone()), Ok(true));
    flow.miss("merge", "default", &[]);
    while flow.asks("land") == 0 {
        flow.settle(flow.only("land"), landed.clone()).unwrap();
        flow.plan();
        flow.miss("merge", "default", &[]);
    }
    let asked = flow.only("land");
    let before = ["implement", "land", "ci", "merge"].map(|stage| flow.works(stage));
    flow.case.redo("merge", "", "합치기만 다시").unwrap();
    flow.plan();
    assert_eq!(flow.run(asked).outcome, Some(Outcome::Superseded));
    flow.pass("merge");
    flow.only("deploy");
    let after = ["implement", "land", "ci", "merge"].map(|stage| flow.works(stage));
    assert_eq!(after, [before[0], before[1], before[2], before[3] + 1]);
    flow.miss("deploy", "main_red", &[]);
    flow.case.redo("deploy", "", "배포만 다시").unwrap();
    flow.plan();
    flow.only("deploy");
    assert_eq!((flow.works("implement"), flow.works("deploy")), (2, 2));
    let again = flow.case.redo("ci", "", "통과한 검사").unwrap_err();
    assert_eq!(again.code, "nothing_to_redo");
}

#[test]
fn a_failed_verification_after_an_ordinary_merge_still_rebuilds() {
    let mut flow = until(Flow::new("code", 0), "verify");
    flow.case.merged = vec![flow.at("land", "")[0].id];
    flow.miss("verify", "default", &[]);
    flow.only("implement");
}

#[test]
fn a_cloud_run_keeps_its_deadline_seat_and_stop_boundary() {
    let mut flow = implementing(None, |_, _, _| Ok(0));
    let id = flow.only("implement");
    let deadline = flow.case.now + Duration::minutes(20);
    let run = flow.case.runs.iter_mut().find(|run| run.id == id).unwrap();
    run.node_id = Some("cloud:fixture".to_owned());
    run.state = State::Consumed;
    run.started_at = None;
    run.deadline_at = Some(deadline);
    run.check_after = Some(flow.case.now + Duration::minutes(15));
    run.evidence[TOOL_INTENT] = json!(true);
    let mut boundary = flow.case.clone();
    for _ in 0..2 {
        flow.case.now += Duration::minutes(1);
        let run = flow.case.runs.iter_mut().find(|r| r.id == id).unwrap();
        run.check_after = None;
        flow.settle(id, json!({"status":"pending", "check_after_s":60}))
            .unwrap();
        assert_eq!(flow.run(id).deadline_at, Some(deadline));
        assert!(flow.run(id).occupies_item_seat());
    }
    assert!(
        boundary
            .runs
            .iter()
            .find(|r| r.id == id)
            .unwrap()
            .occupies_item_seat()
    );
    boundary.release(|_| false);
    assert_eq!(
        boundary.runs.iter().find(|r| r.id == id).unwrap().state,
        State::Consumed
    );
    assert!(boundary.halt(false).is_empty());
    assert_eq!(
        boundary.runs.iter().find(|r| r.id == id).unwrap().state,
        State::Consumed
    );
    let next = flow.run(id).check_after;
    assert!(flow.case.halt(false).is_empty());
    assert_eq!(flow.run(id).check_after, next);
    assert_eq!(flow.case.halt(true), [id]);
    assert_eq!(flow.run(id).check_after, next);
    assert_eq!(flow.run(id).evidence["cancel"], true);
    assert!(flow.run(id).open());
}

#[test]
fn a_shared_review_sends_work_back_to_the_bound_maker_and_asks_after_three_misses() {
    let mut flow = Flow::of(super::definition::shared_game(), "agentdesk", 0);
    flow.plan();
    flow.pass("plan");
    flow.choose("plan_ok", "good");
    for round in 1..=3 {
        for place in ["build", "precheck", "editor", "art_review"] {
            flow.pass(place);
        }
        assert_eq!(flow.works("build"), round);
        let skip = flow.only("review");
        let judged = json!({"status": "ok", "measures": {"skip": false}});
        flow.settle(skip, judged).unwrap();
        flow.plan();
        flow.miss("review", "default", &[]);
    }
    assert_eq!((flow.works("build"), flow.asks("build")), (3, 1));
}

#[test]
fn picked_model_and_effort_apply_when_provider_matches_and_skip_on_fallback() {
    use crate::domain::provider::ProviderKind;

    fn pick_desk<'a>(
        only: &'a str,
        load: &'a dyn Fn(&Stage, &str, &Candidate) -> Result<usize, WaitReason>,
        pick: &'a PickOrder<'a>,
    ) -> Desk<'a> {
        Desk {
            only: Some((only, "")),
            seat: true,
            tools_allowed: true,
            files_available: true,
            repeat: None,
            released: false,
            load,
            pick: Some(pick),
        }
    }
    fn picked(
        provider: ProviderKind,
        model: &str,
        effort: &str,
    ) -> Result<Option<Picked>, WaitReason> {
        Ok(Some(Picked {
            provider,
            model: Some(model.to_owned()),
            effort: Some(effort.to_owned()),
            reason: None,
        }))
    }
    fn summary<'a>(flow: &'a Flow, stage: &str) -> (&'a str, Option<&'a str>, Option<&'a str>) {
        let agent = flow.run(flow.only(stage)).agent().unwrap();
        (
            agent.provider.as_str(),
            agent.model.as_deref(),
            agent.effort.as_deref(),
        )
    }

    fn flow_for(source: Value, skip_design: bool) -> Flow {
        let mut flow = Flow::of(source, "agentdesk", 0);
        flow.case.level = Some("high".into());
        if skip_design {
            flow.case.spec.skip = vec!["design".to_owned()];
        }
        flow
    }

    let mut source = Flow::new("code", 0).source;
    source["roles"]["implementer"] = json!([
        {"agent": "project-agentdesk", "provider": "claude"},
        {"agent": "project-agentdesk", "provider": "codex"},
        {"agent": "project-agentdesk", "provider": "antigravity"},
    ]);

    let mut design_flow = flow_for(source.clone(), false);
    let pick_design = |_: PickRequest| picked(ProviderKind::Codex, "gpt-6.3-astra", "high");
    design_flow
        .case
        .plan(&pick_desk("design", &|_, _, _| Ok(0), &pick_design));
    assert_eq!(summary(&design_flow, "design"), ("codex", None, None));

    let mut impl_flow = flow_for(source.clone(), true);
    let pick_agy = |_: PickRequest| picked(ProviderKind::Antigravity, "gemini-4-carbon", "xhigh");
    let impl_desk = pick_desk("implement", &|_, _, _| Ok(0), &pick_agy);
    impl_flow.case.plan(&impl_desk);
    let picked_run = impl_flow.only("implement");
    assert_eq!(
        summary(&impl_flow, "implement"),
        ("antigravity", Some("gemini-4-carbon"), Some("xhigh"))
    );

    withdraw(&mut impl_flow, "implement");
    impl_flow.case.plan(&impl_desk);
    assert_ne!(impl_flow.only("implement"), picked_run);
    assert_eq!(summary(&impl_flow, "implement"), ("claude", None, None));

    let mut fallback_flow = flow_for(source, true);
    let blocked = |_: &Stage, _: &str, by: &Candidate| {
        (by.provider != "antigravity")
            .then_some(0)
            .ok_or(WaitReason::ProviderLimited)
    };
    fallback_flow
        .case
        .plan(&pick_desk("implement", &blocked, &pick_agy));
    assert_eq!(summary(&fallback_flow, "implement"), ("claude", None, None));
}

fn screen_flow() -> Flow {
    let mut flow = Flow::of(screen_code_source(), "agentdesk", 0);
    flow.case.spec.skip = vec!["design".to_owned()];
    flow
}

fn screen_report(flow: &mut Flow, id: Uuid) -> Value {
    let request = flow.run(id).evidence["screen_request"].clone();
    let mut report = flow.good(id);
    let observe = request["mode"] == "observe";
    let items: Vec<_> = request["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|_| observe)
        .map(|item| {
            json!({"id":item["id"], "status":"passed", "observed_at":flow.case.now,
            "observation":"단계 표시 확인", "evidence":{"kind":"text","text":"화면에 보인 문구"}})
        })
        .collect();
    report["screen_results"] = json!({"version":1, "review_run":request["review_run"],
        "manifest":request["manifest"], "repo":"owner/repo", "land_run":request["target"]["land_run"],
        "head":request["target"]["head"], "pr":request["target"]["pr"], "instance":"test-instance",
        "check_run":request["check_run"], "source":request["source"], "items":items});
    report
}

fn screen_landing(flow: &mut Flow, head: &str) {
    let land = flow.only("land");
    flow.settle(
        land,
        json!({"status":"ok","outputs":{"pr":{"pr":123,"head":head,"repo":"owner/repo"}}}),
    )
    .unwrap();
    flow.plan();
}

#[test]
fn landing_waits_for_the_review_list_and_exact_screen_results() {
    for (empty, fail) in [(false, false), (true, false), (false, true)] {
        let mut flow = screen_flow();
        flow.plan();
        for stage in ["implement", "precheck", "pre_devverify"] {
            flow.pass(stage);
        }
        let first = flow.only("review");
        assert_eq!(flow.run(first).kind, Kind::Skip);
        flow.settle(first, json!({"status":"ok","measures":{"skip":true}}))
            .unwrap();
        assert_eq!(flow.run(first).outcome, Some(Outcome::NotSkipped));
        flow.plan();
        let review = flow.only("review");
        assert_eq!(flow.run(review).kind, Kind::Work);
        screen_landing(&mut flow, &"a".repeat(40));
        flow.pass("ci");
        assert!(flow.at("merge", "").is_empty() && flow.at("devverify", "").is_empty());
        let mut report = flow.good(review);
        assert_eq!(
            code(flow.settle(review, report.clone())),
            "screen_check_missing"
        );
        report["screen_check"] = if empty {
            json!([])
        } else {
            json!([{"id":"projects-board","check":"단계 표시"}])
        };
        flow.settle(review, report).unwrap();
        flow.plan();
        let check = flow.only("devverify");
        let report = screen_report(&mut flow, check);
        let mut missing = report.clone();
        missing.as_object_mut().unwrap().remove("screen_results");
        assert_eq!(code(flow.settle(check, missing)), "screen_evidence_invalid");
        let mut wrong = report.clone();
        wrong["screen_results"]["head"] = json!("b".repeat(40));
        assert_eq!(code(flow.settle(check, wrong)), "screen_evidence_invalid");
        if !empty {
            let mut duplicate = report.clone();
            let items = duplicate["screen_results"]["items"].as_array_mut().unwrap();
            let first = items[0].clone();
            items.push(first);
            assert_eq!(
                code(flow.settle(check, duplicate)),
                "screen_results_mismatch"
            );
            let mut unverified = report.clone();
            unverified["screen_results"]["items"][0]["status"] = json!("unverified");
            assert_eq!(
                code(flow.settle(check, unverified)),
                "screen_check_unverified"
            );
            let mut artifact = report.clone();
            artifact["screen_results"]["items"][0]["evidence"] =
                json!({"kind":"artifact","hash":"missing"});
            assert_eq!(
                code(flow.settle(check, artifact)),
                "screen_evidence_invalid"
            );
        }
        flow.settle(check, report).unwrap();
        flow.plan();
        if !empty {
            assert!(flow.at("merge", "").is_empty());
            let confirm = flow.only("screen_confirm");
            let report = screen_report(&mut flow, confirm);
            let mut wrong = report.clone();
            wrong["screen_results"]["manifest"] = json!("wrong");
            assert_eq!(code(flow.settle(confirm, wrong)), "screen_evidence_invalid");
            if fail {
                let mut report = report;
                report["screen_results"]["items"][0]["status"] = json!("failed");
                flow.settle(confirm, report).unwrap();
                flow.plan();
                assert_eq!(flow.run(confirm).outcome, Some(Outcome::Failed));
                assert!(flow.at("merge", "").is_empty());
                continue;
            }
            flow.settle(confirm, report).unwrap();
            flow.plan();
        } else {
            assert!(flow.at("screen_confirm", "").is_empty());
        }
        let merge = flow.only("merge");
        let rules = serde_json::from_value(json!({"tools":["merge_pr"],"verifier":"devverify","input":"land.pr","screen_check":true})).unwrap();
        assert!(
            flow.case
                .screen_gate_proofs(flow.run(merge), &rules, "owner/repo")
                .is_some()
        );
        assert!(
            flow.case
                .screen_gate_proofs(flow.run(merge), &rules, "owner/other")
                .is_none()
        );
    }
}

#[test]
fn a_skipped_review_carries_only_completed_screen_proof_after_restart() {
    for (complete, new_review) in [(false, false), (true, false), (true, true)] {
        let mut flow = screen_flow();
        flow.plan();
        for stage in ["implement", "precheck", "pre_devverify", "review"] {
            flow.pass(stage);
        }
        let review = flow.only("review");
        let mut report = flow.good(review);
        report["screen_check"] = json!([{"id":"projects-board","check":"단계 표시"}]);
        flow.settle(review, report).unwrap();
        flow.plan();
        screen_landing(&mut flow, &"a".repeat(40));
        flow.pass("ci");
        let check = flow.only("devverify");
        let report = screen_report(&mut flow, check);
        flow.settle(check, report).unwrap();
        flow.plan();
        let confirm = flow.only("screen_confirm");
        if complete {
            let report = screen_report(&mut flow, confirm);
            flow.settle(confirm, report).unwrap();
            flow.plan();
        }
        flow.case.runs = serde_json::from_value(json!(flow.case.runs)).unwrap();
        flow.case.redo("implement", "", "다른 수리").unwrap();
        let cancelled = flow.plan().cancel;
        for id in cancelled {
            flow.case
                .end(id, Outcome::Cancelled, "앞 커밋 변경")
                .unwrap();
        }
        flow.plan();
        for stage in ["implement", "precheck", "pre_devverify"] {
            flow.pass(stage);
        }
        let skip = flow.only("review");
        assert_eq!(flow.run(skip).kind, Kind::Skip);
        flow.settle(skip, json!({"status":"ok","measures":{"skip":!new_review}}))
            .unwrap();
        assert_eq!(
            flow.run(skip).outcome,
            Some(if new_review {
                Outcome::NotSkipped
            } else {
                Outcome::Passed
            })
        );
        flow.plan();
        let root = if new_review {
            let fresh = flow.only("review");
            assert_eq!(flow.run(fresh).kind, Kind::Work);
            let mut report = flow.good(fresh);
            report["screen_check"] = json!([{"id":"projects-board","check":"단계 표시"}]);
            flow.settle(fresh, report).unwrap();
            flow.plan();
            fresh
        } else {
            review
        };
        screen_landing(
            &mut flow,
            &if new_review {
                "a".repeat(40)
            } else {
                "b".repeat(40)
            },
        );
        flow.pass("ci");
        let next = flow.only("devverify");
        let request = &flow.run(next).evidence["screen_request"];
        assert_eq!(request["root_review_run"], json!(root));
        assert_eq!(request["items"][0]["id"], "projects-board");
        assert_eq!(
            request["mode"],
            if complete && !new_review {
                "inherit"
            } else {
                "observe"
            }
        );
        if complete && !new_review {
            assert_eq!(request["source"]["head"], "a".repeat(40));
            assert_eq!(request["source"]["confirm_run"], json!(confirm));
        }
        let report = screen_report(&mut flow, next);
        flow.settle(next, report).unwrap();
        flow.plan();
        if complete && !new_review {
            flow.only("merge");
            assert_eq!(flow.works("screen_confirm"), 1);
        } else {
            flow.only("screen_confirm");
            assert!(flow.at("merge", "").iter().all(|run| !run.open()));
        }
    }
}

#[test]
fn pick_forwards_difficulty_and_clears_legacy_effort_on_two_token_override() {
    use crate::domain::provider::ProviderKind;

    fn pick_desk<'a>(
        only: &'a str,
        load: &'a dyn Fn(&Stage, &str, &Candidate) -> Result<usize, WaitReason>,
        pick: &'a PickOrder<'a>,
    ) -> Desk<'a> {
        Desk {
            only: Some((only, "")),
            seat: true,
            tools_allowed: true,
            files_available: true,
            repeat: None,
            released: false,
            load,
            pick: Some(pick),
        }
    }
    fn answer(
        provider: ProviderKind,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Option<Picked>, WaitReason> {
        Ok(Some(Picked {
            provider,
            model: model.map(str::to_owned),
            effort: effort.map(str::to_owned),
            reason: None,
        }))
    }
    fn summary<'a>(flow: &'a Flow, stage: &str) -> (&'a str, Option<&'a str>, Option<&'a str>) {
        let agent = flow.run(flow.only(stage)).agent().unwrap();
        (
            agent.provider.as_str(),
            agent.model.as_deref(),
            agent.effort.as_deref(),
        )
    }

    let mut source = Flow::new("code", 0).source;
    source["roles"]["implementer"] = json!([
        {
            "agent": "project-agentdesk",
            "provider": "claude",
            "model": "claude-opus-5-6",
            "effort": "high"
        },
        {
            "agent": "project-agentdesk",
            "provider": "codex",
            "model": "gpt-6.3-astra",
            "effort": "high"
        },
        {
            "agent": "project-agentdesk",
            "provider": "antigravity",
            "model": "claude-opus-4-6-thinking",
            "effort": "high"
        },
    ]);
    let flow_for = |level: Option<&str>, skip_design: bool| {
        let mut flow = Flow::of(source.clone(), "agentdesk", 0);
        flow.case.level = level.map(str::to_owned);
        if skip_design {
            flow.case.spec.skip = vec!["design".to_owned()];
        }
        flow
    };

    let difficulty_cases = [
        (Some("top"), "극상", Some("claude-opus-5-6"), Some("max")),
        (Some("극상"), "극상", Some("claude-opus-5-6"), Some("max")),
        (Some("high"), "상", Some("claude-opus-5-6"), Some("high")),
        (Some("상"), "상", Some("claude-opus-5-6"), Some("high")),
        (
            Some("medium"),
            "중",
            Some("claude-sonnet-4-6"),
            Some("medium"),
        ),
        (
            Some("normal"),
            "중",
            Some("claude-sonnet-4-6"),
            Some("medium"),
        ),
        (Some("중"), "중", Some("claude-sonnet-4-6"), Some("medium")),
        (None, "중", Some("claude-sonnet-4-6"), Some("medium")),
        (
            Some("custom"),
            "중",
            Some("claude-sonnet-4-6"),
            Some("medium"),
        ),
        (Some("low"), "하", Some("claude-sonnet-4-6"), Some("medium")),
        (
            Some("small"),
            "하",
            Some("claude-sonnet-4-6"),
            Some("medium"),
        ),
        (Some("하"), "하", Some("claude-sonnet-4-6"), Some("medium")),
    ];
    let calls = std::sync::atomic::AtomicUsize::new(0);
    for (level, expected_difficulty, model, effort) in difficulty_cases {
        let mut flow = flow_for(level, true);
        let pick = |request: PickRequest| {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(request.difficulty, expected_difficulty, "level={level:?}");
            answer(ProviderKind::Claude, model, effort)
        };
        flow.case
            .plan(&pick_desk("implement", &|_, _, _| Ok(0), &pick));
        assert_eq!(
            summary(&flow, "implement"),
            ("claude", model, effort),
            "level={level:?}"
        );
    }
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        difficulty_cases.len()
    );

    let override_cases = [
        (
            ProviderKind::Antigravity,
            Some("gemini-4-carbon-high"),
            None,
            ("antigravity", Some("gemini-4-carbon-high"), None),
        ),
        (
            ProviderKind::Antigravity,
            Some("gemini-4-carbon"),
            Some("xhigh"),
            ("antigravity", Some("gemini-4-carbon"), Some("xhigh")),
        ),
        (
            ProviderKind::Claude,
            Some("claude-opus-5-6"),
            None,
            ("claude", Some("claude-opus-5-6"), None),
        ),
        (
            ProviderKind::Antigravity,
            Some("-bad-model"),
            Some("--bad-effort"),
            (
                "antigravity",
                Some("claude-opus-4-6-thinking"),
                Some("high"),
            ),
        ),
        (
            ProviderKind::Antigravity,
            Some("-bad-model"),
            Some("medium"),
            (
                "antigravity",
                Some("claude-opus-4-6-thinking"),
                Some("medium"),
            ),
        ),
        (
            ProviderKind::Antigravity,
            Some("gemini-4-carbon-high"),
            Some("-bad-effort"),
            ("antigravity", Some("gemini-4-carbon-high"), None),
        ),
    ];
    for (provider, model, effort, expected) in override_cases {
        let mut flow = flow_for(Some("high"), true);
        let pick = |_: PickRequest| answer(provider.clone(), model, effort);
        flow.case
            .plan(&pick_desk("implement", &|_, _, _| Ok(0), &pick));
        assert_eq!(summary(&flow, "implement"), expected);
    }

    let mut fallback_flow = flow_for(Some("high"), true);
    let pick_codex =
        |_: PickRequest| answer(ProviderKind::Codex, Some("gpt-6.3-astra"), Some("xhigh"));
    let block_codex = |_: &Stage, _: &str, by: &Candidate| {
        (by.provider != "codex")
            .then_some(0)
            .ok_or(WaitReason::ProviderLimited)
    };
    fallback_flow
        .case
        .plan(&pick_desk("implement", &block_codex, &pick_codex));
    assert_eq!(
        summary(&fallback_flow, "implement"),
        ("claude", Some("claude-opus-5-6"), Some("high"))
    );

    let mut design_flow = flow_for(Some("high"), false);
    design_flow
        .case
        .plan(&pick_desk("design", &|_, _, _| Ok(0), &pick_codex));
    assert_eq!(summary(&design_flow, "design"), ("codex", None, None));
}

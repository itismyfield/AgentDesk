use super::*;

type Script = fn(&mut Flow, Uuid) -> Option<Value>;

const ORDERS: u64 = 20;

fn every_order(name: &str, script: Script, want: &str) {
    for seed in 0..ORDERS {
        let mut flow = Flow::new(name, seed);
        let status = flow.drive(script);
        assert_eq!(status, ItemStatus::Done, "{:#?}", flow.trace());
        for each in want.split(", ") {
            let (place, works) = each.split_once(' ').unwrap();
            let (least, most) = works.split_once('-').unwrap_or((works, works));
            let ranged = least.parse().unwrap()..=most.parse().unwrap();
            assert!(
                ranged.contains(&flow.works(place)),
                "{each} {:#?}",
                flow.trace()
            );
        }
        finished(&flow);
    }
}

fn finished(flow: &Flow) {
    let trace = flow.trace();
    let board = flow.case.board();
    let views = flow.case.stages(&board);
    assert!(
        views.iter().all(|view| view.state == "passed"),
        "{trace:#?}"
    );
    let mut current = BTreeSet::new();
    let mut accepted = BTreeSet::new();
    let mut scenes = Vec::new();
    for stage in flow.source["stages"].as_array().unwrap() {
        let id = stage["id"].as_str().unwrap();
        let maker = stage["judges"].as_str().unwrap_or(id);
        if flow.case.spec.skip.iter().any(|skip| skip == maker) {
            continue;
        }
        let each = !flow.stage(maker)["each"].is_null();
        let keys = if each {
            scenes.clone()
        } else {
            vec![String::new()]
        };
        for key in keys {
            if maker != id && accepted.contains(&(maker, key.clone())) {
                continue;
            }
            let mut runs = flow.at(id, &key).into_iter().rev();
            let run = runs.find(|run| {
                let kept = run.accepted_by.is_some() || run.outcome == Some(Outcome::Passed);
                let mut refs = run.input.refs.iter();
                kept && run.revoked_at.is_none()
                    && refs.all(|r| {
                        current.contains(&(r.stage.clone(), r.key.clone(), r.hash.clone()))
                    })
            });
            let run = run.unwrap_or_else(|| panic!("I4 {id}[{key}] {trace:#?}"));
            if run.accepted_by.is_some() {
                accepted.insert((id, key.clone()));
            }
            let drafts = run.outputs.iter().flatten();
            for artifact in drafts.flat_map(|draft| draft.outputs.values()) {
                current.insert((id.to_owned(), key.clone(), artifact.hash.clone()));
                let listed = artifact.value.as_ref().and_then(Value::as_array);
                for scene in listed.into_iter().flatten() {
                    let name = scene["key"].as_str().unwrap().to_owned();
                    current.insert((id.to_owned(), name.clone(), digest(scene)));
                    scenes.push(name);
                }
            }
        }
    }
}

#[test]
fn optional_design_uses_its_configured_levels_only() {
    for (required, level, designs) in [
        (json!("small"), "small", 1),
        (json!("small"), "high", 0),
        (json!(null), "small", 1),
        (json!(["small", "top"]), "top", 1),
        (json!(["small", "top"]), "high", 0),
    ] {
        let mut source = yaml(FLOWS[0].2);
        source["stages"][0]["level"] = required;
        let mut flow = Flow::of(source, FLOWS[0].1, 0);
        flow.case.level = Some(level.into());
        assert_eq!(flow.drive(|_, _| None), ItemStatus::Done);
        assert_eq!(flow.works("design"), designs, "{level}");
        assert_eq!(flow.at("design_review", "").is_empty(), designs == 0);
        assert_eq!(flow.works("implement"), 1);
    }
}

#[test]
fn code_runs_every_stage_once_with_or_without_a_design() {
    let once =
        "design 1, implement 1, review 1, land 1, ci 1, merge 1, deploy 1, verify 1, close 1";
    every_order("code", |_, _| None, once);
    for (level, designs) in [
        (Some("small"), 0),
        (None, 0),
        (Some("high"), 1),
        (Some("top"), 1),
        (Some("상"), 1),
        (Some("극상"), 1),
    ] {
        let mut flow = Flow::new("code", 0);
        flow.case.level = level.map(str::to_owned);
        assert_eq!(flow.drive(|_, _| None), ItemStatus::Done);
        assert_eq!(flow.works("design"), designs, "{level:?}");
        assert_eq!(
            flow.at("design_review", "").is_empty(),
            designs == 0,
            "{level:?}"
        );
        assert_eq!(flow.works("implement"), 1);
    }
    for seed in 0..ORDERS {
        let mut flow = Flow::new("code", seed);
        flow.case.spec.skip = vec!["design".to_owned()];
        assert_eq!(flow.drive(|_, _| None), ItemStatus::Done);
        assert_eq!((flow.works("design"), flow.works("design_review")), (0, 0));
        assert_eq!((flow.works("implement"), flow.works("merge")), (1, 1));
    }
}

#[test]
fn pabcd_example_retries_implementation_and_requires_verification_evidence() {
    let source: Value = serde_json::from_str(include_str!(
        "../../../../dashboard/src/components/projects/pabcd.json"
    ))
    .unwrap();
    let mut bound = source.clone();
    for (role, candidates) in bound["roles"].as_object_mut().unwrap() {
        let provider = if role == "reviewer" {
            "codex"
        } else {
            "claude"
        };
        *candidates = json!([{"agent":"project-agentdesk","provider":provider}]);
    }
    let threads = BTreeMap::from([
        (("project-agentdesk".into(), "claude".into()), Ok(())),
        (("project-agentdesk".into(), "codex".into()), Ok(())),
    ]);
    let mut clean = Flow::of(bound.clone(), "agentdesk", 0);
    let ci = clean.case.tools.get_mut("ci_status").unwrap();
    ci.measures = vec!["required_failed".into(), "required_missing".into()];
    ci.fail_classes.clear();
    let problems = clean.case.definition.check(&Catalog {
        tools: &clean.case.tools,
        threads: &threads,
        resources: &resources(),
    });
    assert!(problems.is_empty(), "{problems:?}");
    let status = clean.drive(|flow, id| {
        let run = flow.run(id);
        let input_kind = |stage: &str, output: &str| {
            let mut refs = run.input.refs.iter();
            let by = refs.find(|r| r.stage == stage && r.output == output)?;
            let mut drafts = flow.run(by.run_id).products();
            drafts.find_map(|d| d.get(output)).map(|a| a.kind)
        };
        match run.stage_id.as_str() {
            "a" | "b" => assert_eq!(input_kind("p", "plan"), Some(OutputKind::File)),
            "land" => {
                assert_eq!(run.executor.tool().map(String::as_str), Some("land_pr"));
                let head = run.review_commit("b").expect("PR에 필요한 구현 커밋");
                return Some(json!({"status":"ok", "outputs":{"pr":{"pr":1, "head":head}}}));
            }
            "c" | "d" => {
                assert_eq!(input_kind("land", "pr"), Some(OutputKind::Data));
                assert!(run.review_commit("b").is_some());
                if run.stage_id == "c" {
                    assert_eq!(run.executor.tool().map(String::as_str), Some("ci_status"));
                    return Some(json!({
                        "status":"ok", "measures":{"required_failed":0, "required_missing":0}
                    }));
                }
            }
            _ => {}
        }
        None
    });
    assert_eq!(status, ItemStatus::Done, "{:#?}", clean.trace());
    finished(&clean);
    for seed in 0..ORDERS {
        let mut flow = Flow::of(bound.clone(), "agentdesk", seed);
        flow.plan();
        flow.pass("p");
        flow.pass("a");
        flow.pass("b");
        flow.pass("land");
        let check = flow.only("c");
        assert!(flow.run(check).review_commit("b").is_some());
        let mut report = json!({"status": "ok", "measures": {"required_failed": 0}});
        assert_eq!(
            flow.settle(check, report.clone()).unwrap_err().code,
            "measure_missing"
        );
        assert!(flow.run(check).open());
        assert_eq!(flow.works("d"), 0);
        report["measures"]["required_missing"] = json!(1);
        assert_eq!(flow.settle(check, report.clone()), Ok(true));
        flow.plan();
        assert_eq!(flow.works("d"), 0);
        flow.pass("b");
        flow.pass("land");
        report["measures"]["required_missing"] = json!(0);
        assert_eq!(flow.settle(flow.only("c"), report), Ok(true));
        flow.plan();
        flow.pass("d");
        assert_eq!(flow.plan().status, ItemStatus::Done);
        assert_eq!(
            (flow.works("b"), flow.works("c"), flow.works("d")),
            (2, 2, 1)
        );
        finished(&flow);
    }
    assert!(
        source["roles"]
            .as_object()
            .unwrap()
            .values()
            .all(|c| c.as_array().unwrap().is_empty())
    );
}

fn common_ci_report(flow: &mut Flow, id: Uuid) -> Value {
    let mut report = flow.good(id);
    report["measures"]["required_failed"] = json!(1);
    report["failures"] = json!([{"class": "common", "reasons": ["known failure"], "tests": ["suite::one", "suite::two"]}]);
    report["measures"]["ci_failure_evidence"] = json!({
        "complete": true, "repo": "lab/repo",
        "observations": [
            {"test": "suite::one", "repo": "lab/repo", "source": "main", "run_id": "main-ci", "failed_at": flow.case.now - Duration::hours(24)},
            {"test": "suite::two", "repo": "lab/repo", "source": "item", "item_uid": Uuid::from_u128(42), "run_id": "other-ci", "failed_at": flow.case.now - Duration::minutes(1)}
        ]
    });
    report
}

#[test]
fn a_ci_retry_requires_complete_recent_evidence_for_every_test() {
    for fault in [
        "missing",
        "incomplete",
        "mixed",
        "old",
        "future",
        "same_item",
        "other_repo",
        "missing_checks",
    ] {
        let mut flow = Flow::new("code", 0);
        let status = flow.drive(|flow, id| {
            if !nth(flow, id, "ci", 1) {
                return None;
            }
            let mut report = common_ci_report(flow, id);
            let evidence = &mut report["measures"]["ci_failure_evidence"];
            match fault {
                "missing" => *evidence = Value::Null,
                "incomplete" => evidence["complete"] = json!(false),
                "mixed" => evidence["observations"][1]["test"] = json!("suite::other"),
                "old" => {
                    evidence["observations"][1]["failed_at"] =
                        json!(flow.case.now - Duration::hours(24) - Duration::seconds(1))
                }
                "future" => {
                    evidence["observations"][1]["failed_at"] =
                        json!(flow.case.now + Duration::seconds(1))
                }
                "same_item" => evidence["observations"][1]["item_uid"] = json!(flow.case.item_uid),
                "other_repo" => evidence["observations"][1]["repo"] = json!("different/repo"),
                "missing_checks" => report["measures"]["required_missing"] = json!(1),
                _ => unreachable!(),
            }
            Some(report)
        });
        assert_eq!(status, ItemStatus::Done, "{fault} {:?}", flow.trace());
        assert_eq!(
            (flow.works("ci"), flow.works("implement")),
            (2, 2),
            "{fault}"
        );
    }
}

#[test]
fn a_failed_frame_cannot_authorize_paid_video_even_at_its_retry_limit() {
    let mut source = yaml(FLOWS[2].2);
    let mut stages = source["stages"].as_array_mut().unwrap().iter_mut();
    stages.find(|by| by["id"] == "frame").unwrap()["on_limit"] = json!(["retry", "stop"]);
    let mut flow = Flow::of(source, FLOWS[2].1, 0);
    let mut stopped = false;
    let status = flow.drive(|flow, id| {
        let run = flow.run(id);
        if run.at("frame", "s02") && run.kind == Kind::Limit {
            let choices = &run.input.ask.as_ref().unwrap().options;
            assert!(choices.iter().all(|by| by.key.as_deref() != Some("accept")));
            assert_eq!(flow.works("clip[s02]"), 0);
            flow.case.choose(id, "stop", None).unwrap();
            stopped = true;
        } else if run.at("frame_check", "s02") {
            return Some(flow.bad(id, "default", &[]));
        }
        None
    });
    assert!(stopped);
    assert_eq!(status, ItemStatus::Failed);
    assert_eq!((flow.works("frame[s02]"), flow.works("clip[s02]")), (3, 0));
}

fn redo(flow: &mut Flow) {
    let sent = |run: &&Run| run.outputs.is_some() || run.ended(Outcome::Failed);
    let made = flow.case.runs.iter().filter(sent);
    let made = made.map(|run| (run.stage_id.clone(), run.instance_key.clone()));
    let made: Vec<_> = made.collect();
    let index = flow.rng.gen_range(0..made.len().max(1));
    let Some((stage, key)) = made.get(index) else {
        return;
    };
    let redone = flow.case.redo(stage, key, "다시");
    if redone.is_ok() && stage == "storyboard" {
        flow.redraw();
    }
}

fn action(flow: &mut Flow, run: &Run) -> Value {
    let ahead = flow.lineage(run).into_iter();
    let ahead = ahead.filter(|by| by.ended(Outcome::Passed) && !by.accepted());
    let ahead = ahead.map(|by| (by.stage_id.clone(), by.instance_key.clone()));
    let ahead: Vec<_> = ahead.collect();
    let index = flow.rng.gen_range(0..ahead.len() + 2);
    let Some((stage, key)) = ahead.get(index) else {
        let pick = ["retry_stage", "wait"][index - ahead.len()];
        return json!({"status": "ok", "pick": pick});
    };
    if stage == "storyboard" {
        flow.redraw();
    }
    json!({"status": "ok", "pick": "return_to", "stage": stage, "key": key, "reason": "되돌린다"})
}

fn failure(flow: &mut Flow, run: &Run, most: usize) -> Value {
    let stage = flow.stage(&run.stage_id).clone();
    let listed = stage["on_fail"].as_object().into_iter().flatten();
    let mut classes: BTreeSet<_> = listed.map(|(class, _)| &**class).collect();
    classes.insert("default");
    let index = flow.rng.gen_range(0..classes.len());
    let class = classes.into_iter().nth(index).unwrap();
    let target = flow.target(&stage, class);
    if target == "storyboard" {
        flow.redraw();
    }
    let maker = stage["judges"].as_str().unwrap_or(&run.stage_id);
    let own = &flow.stage(maker)["each"];
    let each = &flow.stage(target)["each"];
    let seen = flow.lineage(run).into_iter();
    let seen = seen.filter(|seen| seen.stage_id == target && !each.is_null() && each != own);
    let keys: Vec<_> = seen.map(|seen| &*seen.instance_key).take(most).collect();
    flow.bad(run.id, class, &keys)
}

fn trouble(flow: &mut Flow, id: Uuid, left: &mut usize) -> Option<Value> {
    let run = flow.run(id).clone();
    let roll = flow.rng.gen_range(0..100);
    let calm = *left == 0 || roll < 50;
    if run.executor == Executor::Decision {
        let options = run.input.ask.clone().unwrap().options.into_iter();
        let keys: Vec<_> = options
            .filter(|option| !option.ends_item || !calm && roll > 95)
            .filter_map(|option| option.key)
            .collect();
        let last = if *left == 0 && run.kind == Kind::Work {
            1
        } else {
            keys.len()
        };
        let choice = &keys[flow.rng.gen_range(0..last)];
        flow.case.choose(id, choice, Some("의견")).unwrap();
        return None;
    }
    if calm {
        return None;
    }
    *left -= 1;
    let options = json!([{"label": "이대로", "key": "keep"}, {"label": "바꿈", "key": "change"}]);
    match roll {
        50..60 => {
            flow.case.end(id, Outcome::Errored, "도구가 죽음").unwrap();
            None
        }
        60..66 => {
            redo(flow);
            None
        }
        _ if run.kind == Kind::Triage => Some(action(flow, &run)),
        _ if run.kind == Kind::Skip => None,
        66..70 => Some(json!({
            "status": "needs_decision",
            "question": format!("어떻게 할까요? ({})", *left),
            "options": options,
        })),
        70..74 => Some(json!({"status": "exception", "reason": "모르겠다"})),
        74..78 => Some(json!({"status": "pending", "check_after_s": 60, "started": roll % 2 == 0})),
        _ => Some(failure(flow, &run, 1 + roll % 2)),
    }
}

fn chaos(name: &str, seeds: std::ops::Range<u64>) {
    for seed in seeds {
        let mut flow = Flow::new(name, seed);
        let mut left = 12;
        let status = flow.drive(|flow, id| trouble(flow, id, &mut left));
        if status == ItemStatus::Done {
            finished(&flow);
            continue;
        }
        let mut runs = flow.case.runs.iter();
        let stopped = runs.any(|run| run.ended(Outcome::Stopped));
        assert!(stopped, "{:#?}", flow.trace());
    }
}

#[test]
fn code_always_ends_whatever_fails() {
    chaos("code", 0..150);
}

#[test]
fn video_always_ends_whatever_fails() {
    chaos("youtube_video", 0..100);
}

#[test]
fn an_agent_resting_on_a_resource_lets_it_go_when_released_or_stopped() {
    type Leave = fn(&mut Case) -> Vec<Uuid>;
    let leaves: [(Leave, State, Option<Outcome>); 2] = [
        (
            |case| {
                case.release(|_| false);
                Vec::new()
            },
            State::Consumed,
            Some(Outcome::NotStarted),
        ),
        (|case| case.halt(false), State::Started, None),
    ];
    for (leave, state, closed) in leaves {
        let mut flow = Flow::new("code", 0);
        flow.case.spec.skip = vec!["design".to_owned()];
        flow.plan();
        let id = flow.only("implement");
        let now = flow.case.now;
        let run = flow.case.runs.iter_mut().find(|run| run.id == id).unwrap();
        run.resource_held = true;
        run.state = state;
        run.started_at = (state == State::Started).then_some(now);
        run.check_after = Some(now);
        let cancel = leave(&mut flow.case);
        assert_eq!(flow.run(id).outcome, closed);
        assert_eq!(cancel == [id], closed.is_none());
        assert_eq!(flow.run(id).resource_held, closed.is_none());
        flow.case
            .end(id, Outcome::Cancelled, "중단했습니다.")
            .unwrap();
        assert!(!flow.run(id).open() && !flow.run(id).resource_held);
    }
}

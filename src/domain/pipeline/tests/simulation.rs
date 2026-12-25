use super::*;
use crate::domain::decision_options;

type Script = fn(&mut Flow, Uuid) -> Option<Value>;

const ORDERS: u64 = 20;
const OPINION: &str = "자막을 키운다";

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
fn code_runs_every_stage_once_with_or_without_a_design() {
    let once =
        "design 1, implement 1, review 1, land 1, ci 1, merge 1, deploy 1, verify 1, close 1";
    every_order("code", |_, _| None, once);
    for seed in 0..ORDERS {
        let mut flow = Flow::new("code", seed);
        flow.case.spec.skip = vec!["design".to_owned()];
        assert_eq!(flow.drive(|_, _| None), ItemStatus::Done);
        assert_eq!((flow.works("design"), flow.works("design_review")), (0, 0));
        assert_eq!((flow.works("implement"), flow.works("merge")), (1, 1));
    }
}

#[test]
fn code_repairs_only_what_the_failed_check_looked_at() {
    every_order(
        "code",
        |flow, id| nth(flow, id, "precheck", 1).then(|| flow.bad(id, "default", &[])),
        "implement 2, precheck 2, review 1, land 1, ci 1",
    );
    every_order(
        "code",
        |flow, id| nth(flow, id, "pre_devverify", 1).then(|| flow.bad(id, "default", &[])),
        "implement 2, pre_devverify 2, review 1, land 1",
    );
    every_order(
        "code",
        |flow, id| nth(flow, id, "review", 1).then(|| flow.bad(id, "default", &[])),
        "implement 2, review 2, land 1-2, ci 1-2, merge 1",
    );
    every_order(
        "code",
        |flow, id| {
            let fails = nth(flow, id, "review", 1) || nth(flow, id, "review", 2);
            fails.then(|| flow.bad(id, "default", &[]))
        },
        "implement 3, review 2, merge 1",
    );
}

#[test]
fn code_sends_conflicts_and_new_failures_back_to_the_implementer() {
    for stage in ["land", "merge"] {
        for seed in 0..ORDERS {
            let mut flow = Flow::new("code", seed);
            let status = flow
                .drive(|flow, id| nth(flow, id, stage, 1).then(|| flow.bad(id, "conflict", &[])));
            assert_eq!(status, ItemStatus::Done);
            assert_eq!(
                (flow.works("implement"), flow.works("review")),
                (2, 1),
                "{:#?}",
                flow.trace()
            );
            assert_eq!(flow.works("deploy"), 1);
            finished(&flow);
        }
    }
    for stage in ["ci", "devverify"] {
        for seed in 0..ORDERS {
            let mut flow = Flow::new("code", seed);
            let status = flow
                .drive(|flow, id| nth(flow, id, stage, 1).then(|| flow.bad(id, "default", &[])));
            assert_eq!(status, ItemStatus::Done);
            assert_eq!(
                (flow.works("implement"), flow.works("review")),
                (2, 1),
                "{:#?}",
                flow.trace()
            );
            assert_eq!((flow.works("land"), flow.works("merge")), (2, 1));
            finished(&flow);
        }
    }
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
fn code_reruns_only_ci_for_known_causes_then_blames_the_change() {
    every_order(
        "code",
        |flow, id| nth(flow, id, "ci", 1).then(|| common_ci_report(flow, id)),
        "ci 2, implement 1, land 1, devverify 1",
    );
    every_order(
        "code",
        |flow, id| nth(flow, id, "ci", 1).then(|| flow.bad(id, "runner", &[])),
        "ci 2, implement 1, land 1",
    );
    every_order(
        "code",
        |flow, id| match flow.case.round(flow.run(id)) {
            1 if nth(flow, id, "ci", 1) => Some(common_ci_report(flow, id)),
            2 if nth(flow, id, "ci", 2) => Some(common_ci_report(flow, id)),
            _ => None,
        },
        "ci 3, implement 2, review 1",
    );
    every_order(
        "code",
        |flow, id| nth(flow, id, "ci", 1).then(|| flow.bad(id, "rebuild", &[])),
        "ci 2, land 2, devverify 1-2, implement 1, review 1",
    );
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

fn verified_by(provider: &str, stage: &Stage, by: &Candidate) -> Result<usize, &'static str> {
    let free = match &*stage.id {
        "implement" => by.provider != provider,
        "verify" => by.provider == provider,
        _ => true,
    };
    free.then_some(0).ok_or("lane_full")
}

#[test]
fn deploy_verification_is_reserved_as_a_lane_with_the_merge_and_rollout_receipts() {
    let desks: [(&str, Load); 3] = [
        ("claude", |stage, _, by| verified_by("claude", stage, by)),
        ("codex", |stage, _, by| verified_by("codex", stage, by)),
        ("antigravity", |stage, _, by| {
            verified_by("antigravity", stage, by)
        }),
    ];
    for (provider, load) in desks {
        let mut flow = Flow::new("code", 0);
        flow.load = load;
        let status = flow.drive(|flow, id| {
            if flow.run(id).stage_id == "verify" {
                let run = flow.run(id);
                let candidate = run.agent().unwrap();
                assert_eq!(candidate.provider, provider);
                assert!(candidate.agent.is_none() && candidate.lane.is_some());
                let refs = &run.input.refs;
                assert!(
                    refs.iter()
                        .any(|by| by.stage == "merge" && by.output == "main_commit")
                );
                assert!(
                    refs.iter()
                        .any(|by| by.stage == "deploy" && by.output == "rollout")
                );
                assert!(
                    refs.iter()
                        .all(|by| flow.run(by.run_id).ended(Outcome::Passed))
                );
            }
            None
        });
        assert_eq!(status, ItemStatus::Done);
        assert_eq!(flow.works("verify"), 1);
    }
}

#[test]
fn code_repeats_the_loop_when_main_or_the_release_is_broken() {
    every_order(
        "code",
        |flow, id| nth(flow, id, "deploy", 1).then(|| flow.bad(id, "main_red", &[])),
        "implement 2, merge 2, deploy 2, verify 1, review 1",
    );
    every_order(
        "code",
        |flow, id| nth(flow, id, "verify", 1).then(|| flow.bad(id, "default", &[])),
        "implement 2, merge 2, deploy 2, verify 2, close 1",
    );
    every_order(
        "code",
        |flow, id| nth(flow, id, "verify", 1).then(|| flow.bad(id, "not_deployed", &[])),
        "implement 1, merge 1, deploy 2, verify 2",
    );
}

#[test]
fn one_commit_failing_every_judge_counts_once() {
    for seed in 0..100 {
        let mut flow = Flow::new("code", seed);
        let status = flow.drive(|flow, id| {
            let run = flow.run(id);
            let mut seen = flow.lineage(run).into_iter();
            let first = seen.any(|seen| seen.at("implement", "") && flow.case.round(seen) == 1);
            let judge = ["review", "ci", "devverify"].contains(&&*run.stage_id);
            let fails = first && judge && run.kind == Kind::Work;
            fails.then(|| flow.bad(id, "default", &[]))
        });
        assert_eq!(status, ItemStatus::Done);
        let rejected = flow.at("implement", "").into_iter();
        let rejected = rejected
            .filter(|run| run.outcome == Some(Outcome::Rejected))
            .count();
        assert_eq!(
            (rejected, flow.asks("implement")),
            (1, 0),
            "{:#?}",
            flow.trace()
        );
    }
}

#[test]
fn the_limit_asks_once_and_the_answer_decides() {
    let fails: Script = |flow, id| {
        let ci = flow.run(id).stage_id == "ci" && flow.case.round(flow.run(id)) <= 5;
        ci.then(|| flow.bad(id, "default", &[]))
    };
    for seed in 0..ORDERS {
        let mut flow = Flow::new("code", seed);
        assert_eq!(flow.drive(fails), ItemStatus::Done);
        assert_eq!(
            (flow.asks("implement"), flow.works("implement")),
            (1, 6),
            "{:#?}",
            flow.trace()
        );

        let mut flow = Flow::new("code", seed);
        let status = flow.drive(|flow, id| {
            if flow.run(id).kind == Kind::Limit {
                flow.case.choose(id, "stop", None).unwrap();
            }
            fails(flow, id)
        });
        assert_eq!(status, ItemStatus::Failed);
        assert_eq!(
            (flow.asks("implement"), flow.works("implement")),
            (1, 5),
            "{:#?}",
            flow.trace()
        );
        flow.case.reopen().unwrap();
        flow.plan();
        flow.only("implement");
        assert_eq!(flow.asks("implement"), 2);
    }
}

#[test]
fn concept_art_redraws_and_registers_the_picked_draft() {
    every_order("concept_art", |_, _| None, "draw 1, evaluate 1, register 1");
    every_order(
        "concept_art",
        |flow, id| nth(flow, id, "inspect", 1).then(|| flow.bad(id, "default", &[])),
        "draw 2, inspect 2, evaluate 1",
    );
    let fails: Script = |flow, id| {
        let failed = flow.run(id).stage_id == "evaluate" && flow.case.round(flow.run(id)) <= 3;
        failed.then(|| flow.bad(id, "default", &[]))
    };
    every_order("concept_art", fails, "draw 4, evaluate 4");
}

#[test]
fn video_redoes_only_the_failed_scene() {
    let scenes = |stage: &str| ["s01", "s02", "s03"].map(|key| format!("{stage}[{key}]"));
    for seed in 0..ORDERS {
        let mut flow = Flow::new("youtube_video", seed);
        assert_eq!(flow.drive(|_, _| None), ItemStatus::Done);
        let once = ["frame", "clip", "voice"].map(scenes).concat();
        assert!(
            once.iter().all(|place| flow.works(place) == 1),
            "{:#?}",
            flow.trace()
        );
        assert_eq!((flow.works("look_sheet"), flow.works("compose")), (1, 1));
        assert!(
            (1..=2).contains(&flow.asks(BUDGET_STAGE)),
            "{:#?}",
            flow.trace()
        );
        finished(&flow);
    }
    every_order(
        "youtube_video",
        |flow, id| {
            let fails =
                nth(flow, id, "frame_check[s02]", 1) || nth(flow, id, "frame_review[s02]", 1);
            fails.then(|| flow.bad(id, "default", &[]))
        },
        "frame[s02] 3, frame[s01] 1, clip[s02] 1, clip[s03] 1",
    );
    every_order(
        "youtube_video",
        |flow, id| nth(flow, id, "voice_check[s02]", 1).then(|| flow.bad(id, "default", &[])),
        "voice[s02] 2, voice[s01] 1, clip[s02] 1, compose 1",
    );
    every_order(
        "youtube_video",
        |flow, id| nth(flow, id, "clip_review[s02]", 1).then(|| flow.bad(id, "frame", &[])),
        "frame[s02] 2, clip[s02] 2, clip[s01] 1, compose 1",
    );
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

#[test]
fn video_review_compares_the_reference_and_redraws_only_the_off_model_scene() {
    for detecting_judge in ["frame_review", "clip_review", "edit_review"] {
        let mut flow = Flow::new("youtube_video", 0);
        type Cast = BTreeMap<String, &'static str>;
        let mut files = BTreeMap::<String, Cast>::new();
        let mut rejected = Vec::new();
        let status = flow.drive(|flow, id| {
            let run = flow.run(id);
            if run.kind != Kind::Work {
                return None;
            }
            let stage = run.stage_id.as_str();
            let read = |source: &str| -> Cast {
                run.input.refs.iter()
                    .filter(|r| r.stage == source)
                    .flat_map(|r| files[&r.hash].clone())
                    .collect()
            };
            let made = match stage {
                "look_sheet" | "frame" => {
                    assert!(matches!(&run.executor, Executor::Tool(call) if call.tool == "image_generate"));
                    let who = if nth(flow, id, "frame[s02]", 1) { "수채화 여우" } else { "수채화 수달" };
                    Some((stage, Cast::from([(run.instance_key.clone(), who)])))
                }
                "clip" => Some(("clip", read("frame"))),
                "compose" => Some(("rough", read("clip"))),
                "edit" => Some(("final", read("compose"))),
                _ => None,
            };
            if let Some((output, cast)) = made {
                assert!(!cast.is_empty(), "{stage} needs a visual input");
                let hash = format!("sha256:{}", digest(&(stage, &cast)));
                files.insert(hash.clone(), cast);
                return Some(json!({"status": "ok", "outputs": {(output): hash}}));
            }
            if !matches!(
                stage,
                "look_sheet_review" | "frame_review" | "clip_review" | "edit_review"
            ) {
                return None;
            }
            let sheet = read("look_sheet");
            assert_eq!(sheet.get(""), Some(&"수채화 수달"), "{stage} needs the reference file");
            if stage != detecting_judge {
                return None;
            }
            let rendered = read(flow.stage(stage)["judges"].as_str().unwrap());
            assert!(!rendered.is_empty(), "{stage} needs the rendered file");
            let off_model: Vec<_> = rendered.into_iter()
                .filter_map(|(key, who)| (who != sheet[""]).then_some(key))
                .collect();
            if off_model.is_empty() {
                return None;
            }
            rejected.extend(off_model.iter().cloned());
            let class = if stage == "frame_review" { "default" } else { "frame" };
            let keys = if stage == "edit_review" { off_model } else { Vec::new() };
            let mut report = flow.good(id);
            let marks = report["criteria"].as_array_mut().unwrap();
            let style = marks.iter_mut().find(|mark| mark["id"] == "style").unwrap();
            *style = json!({"id": "style", "pass": false, "reason": "기준 그림의 수달 대신 여우가 보인다"});
            report["failures"] = json!([{"class": class, "keys": keys}]);
            Some(report)
        });
        assert_eq!(status, ItemStatus::Done);
        assert_eq!(rejected, ["s02"]);
        let reviews = flow.at("look_sheet_review", "");
        assert_eq!(reviews.len(), 1);
        assert!(reviews[0].ended(Outcome::Passed));
        let reviewed = reviews[0].settled_at.unwrap();
        assert!(
            flow.case
                .runs
                .iter()
                .filter(|run| run.stage_id == "frame" && run.worked())
                .all(|run| run.reserved_at >= reviewed)
        );
        let works =
            |stage: &str| ["s01", "s02", "s03"].map(|key| flow.works(&format!("{stage}[{key}]")));
        assert_eq!(works("frame"), [1, 2, 1]);
        assert_eq!(works("voice"), [1, 1, 1]);
        let clips = if detecting_judge == "frame_review" {
            1
        } else {
            2
        };
        assert_eq!(works("clip"), [1, clips, 1]);
        finished(&flow);
    }
}

#[test]
fn video_judges_after_the_merge_can_blame_one_scene() {
    every_order(
        "youtube_video",
        |flow, id| nth(flow, id, "compose_check", 1).then(|| flow.bad(id, "voice", &["s03"])),
        "voice[s03] 2, voice[s01] 1, clip[s03] 2, clip[s01] 1, compose 2",
    );
    every_order(
        "youtube_video",
        |flow, id| nth(flow, id, "edit_review", 1).then(|| flow.bad(id, "clip", &["s01"])),
        "clip[s01] 2, clip[s02] 1, compose 2, edit 2",
    );
    every_order(
        "youtube_video",
        |flow, id| {
            if flow.run(id).stage_id == "approve" && flow.works("approve") == 1 {
                flow.case.choose(id, "rework", Some("자막이 작다")).unwrap();
            }
            None
        },
        "edit 2, edit_review 2, approve 2, compose 1",
    );
}

fn approval(flow: &Flow, id: Uuid) -> Option<String> {
    let run = flow.run(id);
    let ask = run
        .input
        .ask
        .as_ref()
        .filter(|_| run.stage_id == "approve")?;
    let fits = |text: &str| decision_options::fits([text, "", "", ""], &ask.options);
    Some(
        flow.case
            .posted(run, vec![OPINION.to_owned()], "", fits)
            .unwrap(),
    )
}

#[test]
fn a_scene_over_its_limit_uses_its_best_round_and_the_final_approval_lists_it() {
    for seed in 0..ORDERS {
        let mut flow = Flow::new("youtube_video", seed);
        let mut asked = Vec::new();
        let status = flow.drive(|flow, id| {
            asked.extend(approval(flow, id));
            let run = flow.run(id);
            let again = run.at("frame_check", "s03") && flow.case.round(run) > 1;
            if nth(flow, id, "clip_review[s03]", 1) {
                return Some(flow.bad(id, "frame", &[]));
            }
            let fails = run.at("frame_review", "s03") || run.at("clip_review", "s02") || again;
            fails.then(|| flow.bad(id, "default", &[]))
        });
        let trace = flow.trace();
        assert_eq!(status, ItemStatus::Done, "{trace:#?}");
        assert_eq!((flow.asks("frame"), flow.asks("clip")), (0, 0));
        let used = |stage: &str, key: &str| {
            let runs = flow.at(stage, key).into_iter();
            runs.map(Run::accepted).collect::<Vec<_>>()
        };
        assert_eq!(used("frame", "s03"), [true, false, false], "{trace:#?}");
        assert_eq!(used("clip", "s02"), [false, true], "{trace:#?}");
        assert_eq!(used("clip", "s03"), [true], "{trace:#?}");
        let mut missed = flow.at("clip", "s03")[0].failures.iter().flatten();
        assert!(missed.any(|by| by.reasons == ["틀렸다"]), "{trace:#?}");
        assert_eq!(asked.len(), 1);
        for place in ["장면 정지 그림: s03 1회차", "영상 생성: s02 2회차"] {
            assert!(asked[0].contains(place), "{}", asked[0]);
        }
        finished(&flow);
    }
}

#[test]
fn the_final_approval_never_cuts_a_long_list_of_scenes() {
    let mut flow = Flow::new("youtube_video", 0);
    flow.case.cap_usd = Some(1000.0);
    let scenes = (0..32).map(|index| scene(&format!("s{index:039}"), "a"));
    flow.scenes = scenes.collect();
    let mut asked = Vec::new();
    let status = flow.drive(|flow, id| {
        asked.extend(approval(flow, id));
        let fails = flow.run(id).stage_id == "clip_review";
        fails.then(|| flow.bad(id, "default", &[]))
    });
    assert_eq!(status, ItemStatus::Done);
    let whole = format!(
        "agentdesk project run show {}",
        flow.at("approve", "")[0].id
    );
    assert_eq!(asked.len(), 1);
    assert!(asked[0].contains("영상 생성: 32곳"), "{}", asked[0]);
    assert!(asked[0].contains(&whole), "{}", asked[0]);
    assert!(asked[0].contains(OPINION), "{}", asked[0]);
}

#[test]
fn a_person_sends_only_the_second_scene_back_from_the_final_approval() {
    for seed in 0..ORDERS {
        let mut flow = Flow::new("youtube_video", seed);
        let mut sent = false;
        let mut asked = Vec::new();
        let status = flow.drive(|flow, id| {
            asked.extend(approval(flow, id));
            if nth(flow, id, "approve", 1) {
                let note = Some("s02 장면을 다시");
                flow.case.choose(id, "rework", note).unwrap();
            } else if nth(flow, id, "edit", 2) && !sent {
                sent = true;
                flow.case.redo("clip", "s02", "손이 뭉개졌다").unwrap();
            }
            let fails = flow.run(id).at("clip_review", "s02") && !sent;
            fails.then(|| flow.bad(id, "default", &[]))
        });
        let trace = flow.trace();
        assert_eq!(status, ItemStatus::Done, "{trace:#?}");
        let clips = ["s01", "s02", "s03"].map(|key| flow.works(&format!("clip[{key}]")));
        assert_eq!(clips, [1, 3, 1], "{trace:#?}");
        let again = ["compose", "edit", "edit_review", "approve"].map(|stage| flow.works(stage));
        assert_eq!(again, [2, 3, 2, 2], "{trace:#?}");
        assert_eq!((flow.works("frame[s02]"), flow.asks("clip")), (1, 0));
        let listed = asked.iter().map(|question| question.contains("s02"));
        assert_eq!(listed.collect::<Vec<_>>(), [true, false]);
        finished(&flow);
    }
}

#[test]
fn a_voice_longer_than_its_scene_rewrites_that_scene_before_any_clip_of_it() {
    every_order(
        "youtube_video",
        |flow, id| {
            nth(flow, id, "voice_check[s02]", 1).then(|| {
                flow.scenes = json!([scene("s01", "a"), scene("s02", "z"), scene("s03", "c")]);
                flow.bad(id, "overrun", &[])
            })
        },
        "storyboard 2, look_sheet 1, voice[s02] 2, voice[s01] 1, clip[s02] 1, clip[s01] 1, compose 1",
    );
}

#[test]
fn a_new_look_sheet_redraws_every_frame() {
    every_order(
        "youtube_video",
        |flow, id| {
            if nth(flow, id, "compose", 1) {
                flow.case.redo("look_sheet", "", "인물이 다르다").unwrap();
            }
            None
        },
        "look 1, look_sheet 2, frame[s01] 2, frame[s02] 2, frame[s03] 2, voice[s01] 1",
    );
}

#[test]
fn an_edited_storyboard_redoes_only_the_changed_scenes() {
    for seed in 0..100 {
        let mut flow = Flow::new("youtube_video", seed);
        let mut edited = false;
        let status = flow.drive(|flow, _| {
            let made = flow.works("frame[s01]") + flow.works("voice[s01]");
            if !edited && made > 0 && flow.works("compose") == 0 && flow.rng.gen_bool(0.2) {
                edited = true;
                flow.case.redo("storyboard", "", "장면을 바꾼다").unwrap();
                flow.scenes = json!([scene("s01", "a"), scene("s02", "z"), scene("s04", "d")]);
            }
            None
        });
        assert_eq!(status, ItemStatus::Done);
        assert_eq!(flow.works("compose"), 1, "{:#?}", flow.trace());
        assert_eq!(
            (flow.works("clip[s01]"), flow.works("voice[s01]")),
            (1, 1),
            "{:#?}",
            flow.trace()
        );
        assert_eq!(
            flow.works("clip[s04]"),
            usize::from(edited),
            "{:#?}",
            flow.trace()
        );
        finished(&flow);
    }
}

fn redo(flow: &mut Flow) {
    let made = flow.case.runs.iter().filter(|run| run.outputs.is_some());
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
        let mut keys: Vec<_> = options.filter_map(|option| option.key).collect();
        keys.retain(|key| key != "stop" || !calm && roll > 95);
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
        66..70 => Some(
            json!({"status": "needs_decision", "question": "어떻게 할까요?", "options": options}),
        ),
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
fn concept_art_always_ends_whatever_fails() {
    chaos("concept_art", 0..150);
}

#[test]
fn video_always_ends_whatever_fails() {
    chaos("youtube_video", 0..100);
}

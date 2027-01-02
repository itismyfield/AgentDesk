use super::*;

type Found = Vec<(String, String)>;

fn refusals(source: &Value, workspace: &str) -> Vec<Problem> {
    let threads = [
        ("project-agentdesk", "claude"),
        ("project-agentdesk", "codex"),
        ("project-agentdesk", "antigravity"),
        ("ch-ad", "claude"),
        ("ch-ad", "codex"),
        ("personal-obiseo", "claude"),
        ("wtfw", "codex"),
    ];
    let threads =
        threads.map(|(agent, provider)| ((agent.to_owned(), provider.to_owned()), Ok(())));
    let (tools, threads) = (tools(workspace), threads.into());
    let catalog = Catalog {
        tools: &tools,
        threads: &threads,
        resources: &resources(),
    };
    let found = match Definition::parse(source) {
        Ok(definition) => definition.check(&catalog),
        Err(problems) => problems,
    };
    for by in &found {
        let korean = by.detail.chars().any(|c| ('가'..='힣').contains(&c));
        assert!(korean, "{by:?}");
    }
    found
}

fn problems(source: &Value, workspace: &str) -> Found {
    let found = refusals(source, workspace).into_iter();
    found.map(|by| (by.at, by.code.to_owned())).collect()
}

fn patched(flow: &str, stage: &str, patch: Value) -> Found {
    let (_, workspace, text) = FLOWS.iter().find(|by| by.0 == flow).unwrap();
    let mut source = yaml(text);
    if stage.is_empty() {
        merge(&mut source, patch);
    } else {
        let mut stages = source["stages"].as_array_mut().unwrap().iter_mut();
        merge(stages.find(|by| by["id"] == stage).unwrap(), patch);
    }
    problems(&source, workspace)
}

fn by_people(ask: &str, options: &[(&str, &str)]) -> Value {
    let options = options.iter().map(
        |(key, result)| json!({"key": key, "label": format!("{key} 고르기"), "result": result}),
    );
    let options: Vec<_> = options.collect();
    let mut run = json!({"tool": null, "agent": null, "brief": null});
    run["decision"] = json!({"ask": ask, "options": options});
    json!({"run": run, "criteria": null, "on_fail": null})
}

#[test]
fn a_broken_definition_is_refused_at_its_place() {
    type Broken = (String, String, Value, String, String);
    let broken = yaml(include_str!(
        "../../../../tests/fixtures/pipeline/broken.yaml"
    ));
    let broken: Vec<Broken> = serde_json::from_value(broken).unwrap();
    for (flow, stage, patch, at, code) in broken {
        let found = patched(&flow, &stage, patch.clone());
        assert_eq!(found.first(), Some(&(at, code)), "{flow} {stage} {patch}");
    }
    let mut source = yaml(FLOWS[0].2);
    for by in source["roles"]["verifier"].as_array_mut().unwrap() {
        merge(by, json!({"model": "chosen", "effort": "high"}));
    }
    let found = refusals(&source, "agentdesk");
    assert_eq!(found.len(), 3);
    for (index, by) in found.iter().enumerate() {
        assert_eq!(by.at, format!("roles.verifier[{index}]"));
        assert_eq!(by.code, "model_needs_code_stage");
        assert!(
            by.detail
                .contains("커밋을 내거나 검사하는 단계를 맡지 않으니")
        );
    }
    let mut stages = source["stages"].as_array_mut().unwrap().iter_mut();
    let verify = stages.find(|by| by["id"] == "verify").unwrap();
    merge(
        verify,
        json!({"judges": "merge", "needs": ["land"], "on_fail": {"not_deployed": null}}),
    );
    assert_eq!(problems(&source, "agentdesk"), []);
    assert_eq!(
        patched("code", "implement", json!({"resource": "land"})),
        []
    );
    let source = yaml(FLOWS[0].2);
    let original = &source["stages"][2];
    let definition = Definition::parse(&source).unwrap();
    assert_eq!(
        definition.stage("implement").unwrap().digest,
        digest(original)
    );
    let place = "stages.approve.run.decision".to_owned();
    let long = by_people(&"가".repeat(1_400), &[("good", "pass"), ("bad", "fail")]);
    let found = patched("youtube_video", "approve", long);
    assert_eq!(found, [(place, "decision_too_long".to_owned())]);
    let place = "stages.evaluate.run.decision".to_owned();
    let found = by_people("고르세요", &[("good", "pass"), ("bad", "fail")]);
    let found = patched("concept_art", "evaluate", found);
    assert_eq!(found, [(place, "not_allowed_here".to_owned())]);
    let stages = vec![yaml(FLOWS[1].2)["stages"][0].clone(); 31];
    let found = patched("concept_art", "", json!({"stages": stages}));
    assert_eq!(found, [(String::new(), "malformed".to_owned())]);
}

#[test]
fn a_decision_selects_only_distinct_file_outputs_of_the_judged_stage() {
    let mut source = yaml(FLOWS[2].2);
    let stages = source["stages"].as_array_mut().unwrap();
    let maker = stages.iter_mut().find(|by| by["id"] == "edit").unwrap();
    maker["outputs"]["preview"] = json!("file");
    maker["outputs"]["metadata"] = json!("data");
    let bad_caption = "가".repeat(1025);
    maker["outputs"][bad_caption.as_str()] = json!("file");
    maker["outputs"][" "] = json!("file");
    maker["outputs"]["bad\0caption"] = json!("file");
    let index = stages.iter().position(|by| by["id"] == "approve").unwrap();
    let raw_stage = stages[index].clone();
    let original = Definition::parse(&source).unwrap();
    let stage = original.stage("approve").unwrap();
    assert_eq!(stage.digest, digest(&raw_stage));
    let Work::Decision { decision } = &stage.run else {
        panic!("decision");
    };
    assert!(decision.images.is_none());
    assert_eq!(problems(&source, "daily"), []);

    let source_images = |source: &mut Value, images: Value| {
        source["stages"][index]["run"]["decision"]["images"] = images;
    };
    source_images(&mut source, json!(["preview", "final"]));
    assert_eq!(problems(&source, "daily"), []);
    let definition = Definition::parse(&source).unwrap();
    let stage = definition.stage("approve").unwrap();
    let Work::Decision { decision } = &stage.run else {
        panic!("decision");
    };
    assert_eq!(
        decision.images,
        Some(vec!["preview".to_owned(), "final".to_owned()])
    );

    let at = "stages.approve.run.decision.images".to_owned();
    for (images, code) in [
        (json!(["voice"]), "unknown_name"),
        (json!(["metadata"]), "not_allowed_here"),
        (json!([bad_caption]), "malformed"),
        (json!([" "]), "malformed"),
        (json!(["bad\0caption"]), "malformed"),
        (json!([]), "malformed"),
        (json!(["final", "final"]), "malformed"),
        (json!(["final", "preview", "a", "b", "c"]), "malformed"),
        (json!("final"), "malformed"),
        (json!([1]), "malformed"),
        (Value::Null, "malformed"),
    ] {
        source_images(&mut source, images.clone());
        assert_eq!(
            problems(&source, "daily").first(),
            Some(&(at.clone(), code.to_owned())),
            "{images}"
        );
    }
}

#[test]
fn a_judge_needs_a_subject_left_after_every_maker_took_one() {
    let mut source = yaml(FLOWS[0].2);
    let roles = "{designer: [&a {agent: project-agentdesk, provider: codex}], implementer: [*a],
        reviewer: [*a, {agent: project-agentdesk, provider: antigravity}]}";
    merge(&mut source["roles"], yaml(roles));
    source["stages"][5]["on_fail"] = json!({"default": "implement", "design": "design"});
    assert_eq!(problems(&source, "agentdesk"), []);
    source["roles"]["implementer"][0]["provider"] = json!("antigravity");
    let found = refusals(&source, "agentdesk");
    let (at, code) = ("stages.review.run.agent", "judge_without_other_subject");
    assert_eq!(found.len(), 1);
    assert_eq!((&*found[0].at, found[0].code), (at, code));
    for said in ["검사 담당(", "구현과 다른 회사의 AI", "후보를 하나 더"] {
        assert!(found[0].detail.contains(said), "{}", found[0].detail);
    }
    source["roles"]["reviewer"] = json!([{"agent": "ch-ad", "provider": "codex", "level": "top"}]);
    let found = refusals(&source, "agentdesk");
    assert!(found.iter().any(|by| by.at == at));
    for by in found {
        assert_eq!(by.code, code);
        assert!(by.detail.contains("검사 담당이 없으니"), "{}", by.detail);
    }
}

#[test]
fn a_stage_takes_its_own_candidates_over_the_role() {
    let original = yaml(FLOWS[0].2);
    let stage = |id: &str| {
        let mut stages = original["stages"].as_array().unwrap().iter();
        stages.position(|by| by["id"] == id).unwrap()
    };
    let by = |agent: &str, provider: &str| json!([{"agent": agent, "provider": provider}]);
    let own = |picked: &[(&str, Value)]| {
        let mut source = original.clone();
        for (id, candidates) in picked {
            source["stages"][stage(id)]["run"]["candidates"] = candidates.clone();
        }
        source
    };
    let mut alone = own(&[("design", by("ch-ad", "claude"))]);
    alone["roles"].as_object_mut().unwrap().remove("designer");
    let apart = own(&[
        ("implement", by("ch-ad", "claude")),
        ("review", by("project-agentdesk", "codex")),
    ]);
    let file = own(&[
        ("design", by("project-agentdesk", "claude")),
        ("design_review", by("ch-ad", "claude")),
    ]);
    for source in [&alone, &apart, &file] {
        assert_eq!(problems(source, "agentdesk"), []);
    }
    let found = problems(&own(&[("implement", Value::Null)]), "agentdesk");
    let place = "stages.implement.run.candidates".to_owned();
    assert_eq!(found, [(place, "malformed".to_owned())]);
    let digest_of = |source: &Value| {
        let definition = Definition::parse(source).unwrap();
        definition.stage("implement").unwrap().digest.clone()
    };
    assert_eq!(digest_of(&apart), digest_of(&original));
    let same = own(&[
        ("implement", by("project-agentdesk", "claude")),
        ("review", by("ch-ad", "claude")),
    ]);
    let found = refusals(&same, "agentdesk");
    assert!(!found.is_empty());
    let (at, code) = (
        "stages.review.run.candidates",
        "judge_without_other_subject",
    );
    for by in found {
        assert_eq!((&*by.at, by.code), (at, code));
        for said in ["ch-ad/claude", "구현과 다른 회사의 AI", "후보를 하나 더"] {
            assert!(by.detail.contains(said), "{}", by.detail);
        }
    }
}

#[test]
fn a_splitting_definition_lets_the_split_item_pass_over_every_later_stage() {
    let found = |change: &dyn Fn(&mut Value)| {
        let mut source = yaml(FLOWS[0].2);
        change(&mut source);
        let found = refusals(&source, "agentdesk").into_iter();
        found.map(|by| (by.at, by.detail)).collect::<Vec<_>>()
    };
    assert_eq!(found(&|_| ()), []);
    let once =
        "items는 일감을 나누는 단계 하나에서만 데이터로 내고, 그 단계에 optional을 켜 주세요.";
    let design = || ("stages.design.outputs".to_owned(), once.to_owned());
    let required = |by: &mut Value| {
        for stage in &mut by["stages"].as_array_mut().unwrap()[..2] {
            stage.as_object_mut().unwrap().remove("level");
        }
        by["stages"][0]["optional"] = json!(false);
    };
    assert_eq!(found(&required), [design()]);
    let as_file = |by: &mut Value| by["stages"][0]["outputs"]["items"] = json!("file");
    assert_eq!(found(&as_file), [design()]);
    let twice = |by: &mut Value| by["stages"][2]["outputs"]["items"] = json!("data");
    assert_eq!(found(&twice).len(), 2);
    for (index, id, name) in [
        (2, "implement", "구현·수리"),
        (6, "land", "착지 PR"),
        (9, "merge", "머지"),
        (10, "deploy", "배포"),
    ] {
        let required = |by: &mut Value| {
            assert_eq!(by["stages"][index]["id"], id);
            by["stages"][index]["optional"] = json!(false);
        };
        let rule = format!("나눈 일감은 {name} 단계를 건너뛰어야 하니 optional을 켜 주세요.");
        assert_eq!(found(&required), [(format!("stages.{id}.optional"), rule)]);
    }
}

#[test]
fn a_definition_without_items_runs_exactly_as_before() {
    let plain = |by: &mut Value| {
        let stages = by["stages"].as_array_mut().unwrap();
        stages[0]["outputs"]
            .as_object_mut()
            .unwrap()
            .remove("items");
        for stage in &mut stages[1..] {
            stage.as_object_mut().unwrap().remove("optional");
        }
    };
    let mut source = yaml(FLOWS[0].2);
    plain(&mut source);
    assert_eq!(problems(&source, "agentdesk"), []);
    let definition = Definition::parse(&source).unwrap();
    assert!(definition.splitter().is_none() && definition.before_split.is_empty());
    let mut flow = Flow::new("code", 0);
    flow.case.definition = definition;
    let split = json!({"split": ["child"]});
    flow.case.runs.push(Run {
        stage_id: "design".into(),
        outcome: Some(Outcome::Passed),
        state: State::Settled,
        evidence: split,
        ..Run::default()
    });
    assert!(flow.case.split().is_none() && flow.case.to_split().is_none());
    let stages = flow.case.definition.stages.iter();
    let skipped = stages.filter(|stage| flow.case.skipped(stage));
    assert!(skipped.map(|stage| &*stage.id).eq([""; 0]));
}

fn checks() -> Use {
    let checks = json!({
        "project": "agentdesk", "revision": 12, "name": "코드 확인",
        "stages": ["precheck", "review"],
        "bind": {"implement": "build", "pre_devverify": "editor"}});
    serde_json::from_value(checks).unwrap()
}

pub(super) fn game(shared: &Use) -> Value {
    let mut game = yaml(
        r#"
pipeline: game
release_after: submit
roles:
  designer: [{agent: ch-ad, provider: claude}]
  builder: [{agent: ch-ad, provider: codex}]
  reviewer: [{agent: project-agentdesk, provider: claude}, {agent: project-agentdesk, provider: antigravity}]
stages:
  - {id: plan, name: 기획, run: {agent: designer, brief: 기획서를 쓴다}, outputs: {doc: file}}
  - id: plan_ok
    name: 기획 승인
    judges: plan
    run: {decision: {ask: 이대로 만들까요?, options: [{key: good, label: 좋아요, result: pass}, {key: again, label: 다시, result: fail}]}}
  - {id: build, name: 만들기, needs: [plan], run: {agent: builder, brief: 만든다}, outputs: {commit: commit}}
  - id: editor
    name: 편집기 확인
    judges: build
    needs: [precheck]
    run: {tool: devverify}
    pass: [{measure: providers_failed, op: "==", value: 0}]
  - id: art_review
    name: 그림 확인
    judges: build
    needs: [editor]
    run: {agent: reviewer, brief: 그림을 본다}
    criteria: [{id: art, text: 그림이 맞다}]
  - id: approve
    name: 승인
    judges: build
    needs: [review, art_review]
    run: {decision: {ask: 낼까요?, options: [{key: good, label: 좋아요, result: pass}, {key: again, label: 다시, result: fail}]}}
  - {id: submit, name: 제출, needs: [build], run: {tool: close_issue}, outputs: {done: data}}
"#,
    );
    let stages = game["stages"].as_array_mut().unwrap();
    let shared = shared.expand(&yaml(FLOWS[0].2)).unwrap();
    stages.splice(3..3, shared);
    game
}

pub(super) fn shared_game() -> Value {
    game(&checks())
}

#[test]
fn shared_stages_join_another_definition_under_their_bound_names() {
    assert_eq!(problems(&shared_game(), "agentdesk"), []);
    let found = |edit: &dyn Fn(&mut Use)| {
        let mut shared = checks();
        edit(&mut shared);
        problems(&game(&shared), "agentdesk")
    };
    let at = |place: &str, code: &str| (place.to_owned(), code.to_owned());
    let twice = found(&|by| drop(by.bind.insert("review".into(), "art_review".into())));
    assert!(twice.contains(&at("stages.art_review", "duplicate_name")));
    let splits = found(&|by| by.stages.insert(0, "design".into()));
    let skipped = ["stages.plan.optional", "stages.build.optional"];
    assert_eq!(splits, skipped.map(|place| at(place, "not_allowed_here")));
}

#[test]
fn a_shared_stage_keeps_its_candidates_digest_and_every_bound_reference() {
    let mut source = yaml(FLOWS[0].2);
    let own = json!([{"agent": "project-agentdesk", "provider": "antigravity"}]);
    source["stages"][5]["run"]["candidates"] = own.clone();
    let mut shared = checks();
    shared.bind = ["implement", "pre_devverify"]
        .map(|id| (id.into(), id.into()))
        .into();
    let digest = |stage: &Value| {
        let alone = json!({"pipeline": "alone", "stages": [stage]});
        Definition::parse(&alone).unwrap().stages.remove(0).digest
    };
    for stage in shared.expand(&source).unwrap() {
        let original = stage_of(&source, stage["id"].as_str().unwrap()).unwrap();
        assert_eq!((&stage, digest(&stage)), (original, digest(original)));
    }
    let review = checks().expand(&source).unwrap().remove(1);
    assert_eq!(review["run"]["candidates"], own);
    let written = json!({"stages": [
        {"id": "a", "judges": "b", "needs": ["b", "c"], "on_fail": {"default": "b", "x": "a"}},
        {"id": "b", "each": "a.b", "on_fail": "a"}]});
    (shared.stages, shared.bind) = (
        vec!["a".into(), "b".into()],
        [("a", "b"), ("b", "z"), ("c", "c")]
            .map(|(from, to)| (from.into(), to.into()))
            .into(),
    );
    let bound = json!([
        {"id": "b", "judges": "z", "needs": ["z", "c"], "on_fail": {"default": "z", "x": "b"}},
        {"id": "z", "each": "b.b", "on_fail": "b"}]);
    assert_eq!(json!(shared.expand(&written).unwrap()), bound);
}

#[test]
fn use_expand_refuses_unbound_external_reference_and_unused_bind_key() {
    let source = json!({"stages": [
        {"id": "make"}, {"id": "lint"},
        {"id": "check", "judges": "make", "needs": ["lint"], "on_fail": {"default": "make"}, "each": "make.list"}
    ]});
    let refused = |bind: Value| {
        let shared = json!({"project": "base", "revision": 1, "name": "묶음", "stages": ["check"], "bind": bind});
        let shared: Use = serde_json::from_value(shared).unwrap();
        format!("{:?}", shared.expand(&source).unwrap_err())
    };
    let unbound = refused(json!({"make": "write"}));
    assert!(unbound.contains("stages.check.needs"), "{unbound}");
    let unused = refused(json!({"make": "write", "lint": "ed", "ghost": "x"}));
    assert!(unused.contains("ghost"), "{unused}");
}

#[test]
fn screen_gate_refuses_definitions_that_can_bypass_verification() {
    let source = screen_code_source();
    assert!(
        refusals(&source, "agentdesk").is_empty(),
        "{:?}",
        refusals(&source, "agentdesk")
    );
    for (stage, patch) in [
        ("devverify", json!({"needs": ["pre_devverify"]})),
        ("screen_confirm", json!({"needs": ["review"]})),
        ("screen_confirm", json!({"judges": "implement"})),
        ("land", json!({"level": "high"})),
    ] {
        let mut bad = source.clone();
        let target = bad["stages"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|by| by["id"] == stage)
            .unwrap();
        merge(target, patch);
        assert!(
            refusals(&bad, "agentdesk")
                .iter()
                .any(|p| p.code == "screen_gate_invalid"),
            "{stage}"
        );
    }
    let mut flat = source.clone();
    let stages = flat["stages"].as_array_mut().unwrap();
    stages[0]["outputs"]
        .as_object_mut()
        .unwrap()
        .remove("items");
    for stage in &mut stages[1..] {
        stage.as_object_mut().unwrap().remove("optional");
    }
    assert!(
        refusals(&flat, "agentdesk").is_empty(),
        "{:?}",
        refusals(&flat, "agentdesk")
    );
    let land = flat["stages"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|by| by["id"] == "land")
        .unwrap();
    land["optional"] = json!(true);
    assert!(
        refusals(&flat, "agentdesk")
            .iter()
            .any(|p| p.code == "screen_gate_invalid"),
        "non-split optional land"
    );
    let mut flow = Flow::of(source.clone(), "agentdesk", 0);
    flow.case.spec.skip = vec![
        "design".to_owned(),
        "implement".to_owned(),
        "land".to_owned(),
    ];
    assert!(
        flow.case
            .skipped(flow.case.definition.stage("design").unwrap())
    );
    assert!(
        !flow
            .case
            .skipped(flow.case.definition.stage("implement").unwrap())
    );
    assert!(
        !flow
            .case
            .skipped(flow.case.definition.stage("land").unwrap())
    );
    let rules: LandingRules = serde_json::from_value(
        json!({"tools":["merge_pr"],"verifier":"devverify","input":"land.pr","screen_check":true}),
    )
    .unwrap();
    assert!(
        Definition::parse(&source)
            .unwrap()
            .screen_landing_rules(&rules)
    );
    for patch in [
        json!({"verifier":"ci_status"}),
        json!({"input":"land.other"}),
    ] {
        let mut written = serde_json::to_value(&rules).unwrap();
        merge(&mut written, patch);
        let wrong = serde_json::from_value(written).unwrap();
        assert!(
            !Definition::parse(&source)
                .unwrap()
                .screen_landing_rules(&wrong)
        );
    }
    assert!(
        !Definition::parse(&yaml(FLOWS[0].2))
            .unwrap()
            .screen_landing_rules(&rules)
    );
}

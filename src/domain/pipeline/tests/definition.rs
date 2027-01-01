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

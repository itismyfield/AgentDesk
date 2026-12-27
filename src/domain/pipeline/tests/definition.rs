use super::*;

type Found = Vec<(String, String)>;

fn problems(source: &Value, workspace: &str) -> Found {
    let threads = [
        ("project-agentdesk", "claude"),
        ("project-agentdesk", "codex"),
        ("project-agentdesk", "antigravity"),
        ("ch-ad", "claude"),
        ("ch-ad", "codex"),
        ("personal-obiseo", "claude"),
        ("wtfw", "codex"),
    ];
    let threads = threads.map(|(agent, provider)| (agent.to_owned(), provider.to_owned()));
    let (tools, threads) = (tools(workspace), threads.into());
    let catalog = Catalog {
        tools: &tools,
        threads: &threads,
    };
    let found = match Definition::parse(source) {
        Ok(definition) => definition.check(&catalog),
        Err(problems) => problems,
    };
    let found = found.into_iter().map(|by| (by.at, by.code.to_owned()));
    found.collect()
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
fn the_three_flows_and_their_variants_are_saved() {
    for (_, workspace, text) in FLOWS {
        assert_eq!(problems(&yaml(text), workspace), []);
    }
    let batch = json!({"needs": ["implement"], "run": {"tool": "land_pr_batch"}});
    assert_eq!(patched("code", "land", batch), []);
    let either = by_people("이대로 갈까요?", &[("good", "pass"), ("bad", "fail")]);
    for stage in ["script_review", "edit_review"] {
        assert_eq!(patched("youtube_video", stage, either.clone()), []);
    }
    let redraw = by_people("고르세요", &[("redraw", "fail")]);
    assert_eq!(patched("concept_art", "evaluate", redraw), []);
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
fn a_judge_needs_a_subject_left_after_every_maker_took_one() {
    let mut source = yaml(FLOWS[0].2);
    let roles = "{designer: [&a {agent: project-agentdesk, provider: codex}], implementer: [*a],
        reviewer: [*a, {agent: project-agentdesk, provider: antigravity}]}";
    merge(&mut source["roles"], yaml(roles));
    source["stages"][5]["on_fail"] = json!({"default": "implement", "design": "design"});
    assert_eq!(problems(&source, "agentdesk"), []);
    source["roles"]["implementer"][0]["provider"] = json!("antigravity");
    let found = problems(&source, "agentdesk");
    let (at, code) = ("stages.review.run.agent", "judge_without_other_subject");
    assert_eq!(found, [(at.to_owned(), code.to_owned())]);
}

#[test]
fn a_digest_ignores_the_order_of_keys_and_runs_survive_json() {
    let one: Value = serde_json::from_str(r#"{"b":{"d":1,"c":2},"a":3}"#).unwrap();
    let two: Value = serde_json::from_str(r#"{"a":3,"b":{"c":2,"d":1}}"#).unwrap();
    assert_eq!(digest(&one), digest(&two));
    for (name, _, _) in FLOWS {
        let mut flow = Flow::new(name, 0);
        flow.drive(|_, _| None);
        let stored = json!(flow.case.runs).to_string();
        let loaded: Vec<Run> = serde_json::from_str(&stored).unwrap();
        assert_eq!(loaded, flow.case.runs);
    }
}

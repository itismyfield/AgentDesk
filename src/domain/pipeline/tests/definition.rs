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

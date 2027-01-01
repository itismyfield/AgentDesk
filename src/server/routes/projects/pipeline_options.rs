use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use crate::domain::pipeline::{Definition, Tool};
use crate::domain::provider::ProviderKind;
use crate::services::chat::models::known_models;

fn choice(value: &str, label: &str, description: &str) -> Value {
    json!({ "value": value, "label": label, "description": description })
}

fn work(name: &str) -> (&str, &str) {
    match name {
        "code_ready_check" => (
            "제출 전 점검",
            "코드를 올렸는지, 얼마나 바뀌었는지 확인해요.",
        ),
        "land_pr" => ("합칠 준비", "변경 사항을 합칠 요청을 만들어요."),
        "ci_status" => (
            "자동 검사",
            "필수 검사 결과가 모두 있고 통과했는지 확인해요.",
        ),
        "merge_pr" => ("합치기", "승인한 코드를 기본 브랜치에 합쳐요."),
        "deploy_seen" => ("배포 확인", "합친 코드를 배포했는지 확인해요."),
        "close_issue" => ("이슈 닫기", "작업을 마친 이슈를 닫아요."),
        _ => (name, "작업 공간에 등록한 이 도구를 서버가 실행해요."),
    }
}

fn role(name: &str) -> (&str, &str) {
    match name {
        "implementer" => ("구현", "코드를 고치고 변경 사항을 올려요."),
        "reviewer" => ("리뷰", "변경 내용이 완료 기준에 맞는지 살펴봐요."),
        "verifier" => ("검증", "배포 뒤에 완료 기준을 다시 확인해요."),
        "triage" => ("분류", "막힌 일감을 어떻게 처리할지 정해요."),
        _ => (name, "이 역할에 등록한 후보에게 맡겨요."),
    }
}

fn reason(name: &str) -> Value {
    let label = match name {
        "default" => "실패하면",
        "evidence" => "근거가 부족하면",
        "not_deployed" => "배포 전이면",
        "conflict" => "코드가 충돌하면",
        "main_red" => "합친 뒤 검사 실패",
        _ => name,
    };
    choice(name, label, "이 이유로 실패하면 지정한 단계로 돌아가요.")
}

fn measure(name: &str, stages: &[Value], tool: &str) -> Value {
    let (label, detail, unit) = match name {
        "pushed" => (
            "코드를 올렸어요",
            "원격 저장소에 코드를 올렸는지 확인해요.",
            "",
        ),
        "prod_net" => ("늘어난 코드", "추가한 줄에서 지운 줄을 빼요.", "줄"),
        "high_paths" => (
            "따로 허락이 필요한 파일",
            "허락을 받아야 하는 파일을 몇 개 고쳤는지 세요.",
            "개",
        ),
        "required_failed" => ("필수 검사 실패", "통과하지 못한 필수 검사를 세요.", "건"),
        "required_missing" => ("결과 없는 필수 검사", "결과가 없는 필수 검사를 세요.", "건"),
        _ => (name, "도구가 보고한 값을 기준과 비교해요.", ""),
    };
    let mut option = choice(name, label, detail);
    let gates = stages
        .iter()
        .filter(|s| s["run"]["tool"] == tool)
        .flat_map(|s| s["pass"].as_array().into_iter().flatten());
    let mut samples = gates.filter(|g| g["measure"] == name).map(|g| &g["value"]);
    option["boolean"] = json!(name == "pushed" || samples.any(Value::is_boolean));
    option["unit"] = json!(unit);
    if name == "high_paths" {
        option["zero"] = json!("따로 허락이 필요한 파일은 안 고침");
    }
    option
}

fn model(by: Value) -> (String, Value) {
    let text = |field: &str, missing| by[field].as_str().unwrap_or(missing);
    let fields = ["agent", "provider", "model", "effort"];
    let value = fields.map(|field| text(field, "")).join("/");
    let name = text("provider", "");
    let provider = ProviderKind::canonical_short_name(name).unwrap_or(name);
    let (model, effort) = (text("model", "기본 모델"), text("effort", "기본 강도"));
    let place = text("agent", "");
    let label = [provider, model, effort, place].join(" · ");
    let description = format!("{place}에서 {provider}가 작업해요.");
    let mut option = choice(&value, &label, &description);
    option["provider"] = json!(provider);
    option["by"] = by;
    (value, option)
}

fn models(threads: &[Value], sized: bool) -> Vec<Value> {
    let mut offered = Vec::new();
    for by in threads {
        let (agent, provider) = (&by["agent"], by["provider"].as_str().unwrap_or_default());
        offered.push(json!({"agent": agent, "provider": provider}));
        if sized {
            offered.push(by.clone());
            for known in known_models(&ProviderKind::from_str_or_unsupported(provider)) {
                offered.push(json!({"agent": agent, "provider": provider, "model": known.value}));
            }
        }
    }
    let options: BTreeMap<_, _> = offered.into_iter().map(model).collect();
    options.into_values().collect()
}

pub(super) fn bounded_draft(source: &Value) -> bool {
    let listed = |rows: &Value| {
        rows.as_array()
            .is_some_and(|rows| rows.len() <= 100 && rows.iter().all(Value::is_object))
    };
    let staged = |stage: &Value| {
        let own = stage.pointer("/run/candidates");
        stage.is_object() && own.is_none_or(|own| own.is_null() || listed(own))
    };
    source["stages"]
        .as_array()
        .is_some_and(|stages| stages.len() <= 30 && stages.iter().all(staged))
        && source.get("roles").is_none_or(|roles| {
            roles.as_object().is_some_and(|roles| {
                roles.len() <= 100
                    && roles
                        .iter()
                        .all(|(name, rows)| !name.is_empty() && name.len() <= 100 && listed(rows))
            })
        })
}

pub(super) fn list(
    tools: &BTreeMap<String, Tool>,
    source: &Value,
    threads: &[Value],
    draft: bool,
) -> Value {
    let stages = source["stages"].as_array().map_or(&[][..], Vec::as_slice);
    let definition = Definition::parse(source).ok();
    let shared = source["roles"].as_object().into_iter().flatten();
    let shared = shared.map(|(id, listed)| (id.as_str(), listed));
    let own = stages.iter().filter_map(|stage| {
        let run = &stage["run"];
        Some((run["agent"].as_str()?, &run["candidates"]))
    });
    let mut roles = Vec::new();
    let mut seen = BTreeSet::new();
    for (id, listed) in shared.chain(own) {
        let empty = draft && listed.as_array().is_some_and(Vec::is_empty);
        if (listed[0].is_object() || empty) && seen.insert(id) {
            let (label, description) = role(id);
            let mut item = choice(id, label, description);
            let sized = definition.as_ref().is_some_and(|by| by.takes_model(id));
            item["models"] = json!(models(threads, sized));
            roles.push(item);
        }
    }
    let mut actions = Vec::new();
    if !roles.is_empty() {
        actions.push(choice(
            "",
            "에이전트에게 맡기기",
            "정해진 역할과 지시문에 따라 작업해요.",
        ));
    }
    for (id, tool) in tools {
        let (label, description) = work(id);
        let mut item = choice(id, label, description);
        let measures: Vec<_> = tool
            .measures
            .iter()
            .map(|m| measure(m, stages, id))
            .collect();
        let failures: Vec<_> = tool.fail_classes.iter().map(|s| reason(s)).collect();
        item["measures"] = json!(measures);
        item["failures"] = json!(failures);
        let example = stages.iter().find(|s| s["run"]["tool"] == *id);
        item["outputs"] = example
            .and_then(|s| s.get("outputs"))
            .cloned()
            .unwrap_or_else(|| json!({"result":"data"}));
        actions.push(item);
    }
    let mut classes = BTreeSet::from(["default"]);
    let mut targets = Vec::new();
    for stage in stages {
        if let Some(routes) = stage["on_fail"].as_object() {
            classes.extend(routes.keys().map(String::as_str));
        }
        let run = &stage["run"];
        let description = if let Some(tool) = run["tool"].as_str() {
            work(tool).1
        } else if let Some(agent) = run["agent"].as_str() {
            role(agent).1
        } else {
            "사람이 결과를 보고 결정해요."
        };
        targets
            .push(json!({"value":stage["id"], "label":stage["name"], "description":description}));
    }
    let failures: Vec<_> = classes.into_iter().map(reason).collect();
    json!({
        "actions": actions, "roles": roles, "stages": targets, "failures": failures,
        "operators": Definition::comparisons(),
        "booleans": [
            choice("true", "예", "이 조건이 맞으면 통과해요."),
            choice("false", "아니요", "이 조건이 맞지 않으면 통과해요.")
        ]
    })
}

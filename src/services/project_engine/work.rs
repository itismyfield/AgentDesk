use serde_json::{Map, Value, json};

use crate::db::projects::items::Item;
use crate::db::projects::runs::Open;
use crate::domain::pipeline::{
    Artifact, BUDGET_STAGE, Candidate, Case, CloudConfig, Criteria, Criterion, Executor, ITEMS,
    Kind, Outcome, OutputKind, Part, Run, Stage, Work,
};

const TITLE_CHARS: usize = 100;
const TRIAGE: &str = "멈춘 실행입니다. 기록을 읽고 할 일을 하나만 고르세요. \
    retry_stage는 이 단계를 다시, return_to는 앞 단계(stage, key)부터 다시, wait는 그대로 기다리기입니다. \
    규칙으로 정할 수 없으면 needs_decision과 질문, 선택지(고르면 일어나는 일을 detail에)로 사람에게 물으세요.";

pub(super) fn title(open: &Open, run: &Run) -> String {
    let number = open.item.issue_number.map(|by| format!("#{by} "));
    named(open, run, &number.unwrap_or_default())
}

pub(super) fn label(open: &Open, run: &Run) -> String {
    named(open, run, &format!("{} ", open.item.id))
}

pub(super) fn short_title(title: &str) -> String {
    title.chars().take(TITLE_CHARS).collect()
}

pub(super) fn shown(text: &str) -> Option<String> {
    let masked = crate::utils::redact::redact_known_secrets(text);
    crate::domain::tool_summary::safe_section(&masked)
        .map(|text| short_title(&text.split_whitespace().collect::<Vec<_>>().join(" ")))
        .filter(|text| !text.is_empty())
}

pub(crate) fn shown_title(title: &str) -> String {
    shown(title).unwrap_or_else(|| "제목 표시 생략".into())
}

fn named(open: &Open, run: &Run, item: &str) -> String {
    let stage = open.case.definition.stage(&run.stage_id);
    let stage = match stage {
        Some(stage) => &*stage.name,
        None if run.stage_id == BUDGET_STAGE => "예산",
        None => &*run.stage_id,
    };
    let kind = if run.kind == Kind::Triage {
        " 예외 판단"
    } else {
        ""
    };
    let key = match &*run.instance_key {
        "" => String::new(),
        key => format!("[{key}]"),
    };
    let name = short_title(&open.item.title);
    format!("{item}{stage}{key}{kind}: {name}")
}

pub(super) fn past<'a>(
    case: &'a Case,
    run: &'a Run,
) -> impl DoubleEndedIterator<Item = &'a Run> + Clone {
    let earlier = move |old: &&Run| old.beside(run) && old.attempt < run.attempt && !old.open();
    case.runs.iter().filter(earlier)
}

pub(super) fn commit(run: &Run) -> Option<&str> {
    let drafts = run.outputs.iter().flatten();
    let mut made = drafts.flat_map(|draft| draft.outputs.values());
    made.find(|by| by.kind == OutputKind::Commit)
        .map(|by| &*by.hash)
}

pub(super) fn base<'a>(case: &'a Case, run: &'a Run) -> Option<&'a str> {
    let given = |id| case.runs.iter().find(|by| by.id == id).and_then(commit);
    let own = past(case, run).rev().find_map(commit);
    own.or_else(|| run.input.refs.iter().find_map(|by| given(by.run_id)))
}

pub(super) fn feedback(case: &Case, run: &Run) -> Vec<Value> {
    let judged = |old: &&Run| old.worked() && !old.ended(Outcome::Errored);
    let mut rounds = past(case, run).rev().filter(judged);
    let mut same = rounds.clone();
    let last = same.find(|old| old.input_digest == run.input_digest);
    let latest = last.or(rounds.next());
    let failures = latest.iter().flat_map(|old| old.failures.iter().flatten());
    let failures = failures.filter(|failure| last.is_some() || failure.from.is_none());
    let mut listed: Vec<_> = failures.map(|failure| json!(failure)).collect();
    let since = last.map_or(0, |old| old.attempt);
    let granted = |old: &&Run| old.attempt > since && old.ended(Outcome::Granted);
    for by in past(case, run).filter(granted) {
        let ask = by.input.ask.iter().flat_map(|ask| &ask.options);
        let Some(verdict) = &by.verdict else {
            continue;
        };
        let chosen = ask
            .filter(|option| option.key == verdict.choice)
            .map(|by| &*by.label);
        let note = verdict
            .comment
            .as_deref()
            .or(verdict.report["reason"].as_str());
        let reasons: Vec<_> = chosen.chain(note).collect();
        listed.push(json!({"class": "answer", "reasons": reasons, "from": by.id}));
    }
    listed
}

pub(super) fn reasons(case: &Case, run: &Run) -> Vec<String> {
    let watched = case.runs.iter().find(|by| run.target_run_id == Some(by.id));
    let mut listed = Vec::new();
    for field in ["exception", "error"] {
        let why = watched.and_then(|by| by.evidence[field].as_str());
        listed.extend(why.map(str::to_owned));
    }
    let given = feedback(case, run);
    let given = given
        .iter()
        .flat_map(|by| by["reasons"].as_array().into_iter().flatten());
    listed.extend(given.filter_map(Value::as_str).map(str::to_owned));
    if run.kind == Kind::Work && run.executor == Executor::Decision {
        for (stage, runs) in case.taken_as_best(&run.input) {
            for made in runs {
                let failures = made.failures.iter().flatten();
                let why: Vec<_> = failures
                    .flat_map(|by| &by.reasons)
                    .map(|by| &**by)
                    .collect();
                let place = case.place(made);
                listed.push(format!("{} {place}: {}", stage.name, why.join("; ")));
            }
        }
    }
    listed
}

fn artifact(made: &Artifact, api: &str) -> Value {
    match made.kind {
        OutputKind::Commit => json!({"kind": "commit", "hash": made.hash}),
        OutputKind::Data => json!({"kind": "data", "hash": made.hash, "value": made.value}),
        OutputKind::File => {
            let url = format!("{api}/api/project-artifacts/{}", made.hash);
            json!({"kind": "file", "hash": made.hash, "url": url})
        }
    }
}

fn inputs(case: &Case, run: &Run, api: &str) -> Value {
    let (names, stage) = (&run.input.candidates, case.definition.stage(&run.stage_id));
    let judged = stage.and_then(Stage::judges);
    let several = stage.is_some_and(|stage| case.definition.by_draft(stage));
    let mut inputs = json!({});
    for by in &run.input.refs {
        let own = judged == Some(&*by.stage);
        let made = case.runs.iter().find(|made| made.id == by.run_id);
        for draft in made
            .into_iter()
            .flat_map(|made| made.outputs.iter().flatten())
        {
            let made = draft
                .outputs
                .get(&by.output)
                .filter(|made| made.hash == by.hash);
            let Some(made) = made.filter(|_| !own || names.contains(&draft.name)) else {
                continue;
            };
            let mut place = &mut inputs[&by.stage];
            if !by.key.is_empty() && by.key != run.instance_key {
                place = &mut place[&by.key];
            }
            if own && several {
                place = &mut place[&draft.name];
            }
            place[&by.output] = artifact(made, api);
        }
    }
    inputs
}

fn verdicts(case: &Case, run: &Run) -> Vec<Value> {
    let seen = |by: &Run| {
        let mut refs = by.input.refs.iter();
        refs.any(|own| run.input.refs.iter().any(|r| r.run_id == own.run_id))
    };
    let judged = case
        .runs
        .iter()
        .filter(|by| !by.open() && by.id != run.id && seen(by));
    let judged = judged.filter_map(|by| {
        let judges = case.definition.stage(&by.stage_id)?.judges().is_some();
        let report = &by.verdict.as_ref()?.report;
        (judges && !report.is_null()).then(|| {
            json!({"stage": by.stage_id, "key": by.instance_key, "outcome": by.outcome, "report": report})
        })
    });
    judged.collect()
}

pub(super) fn item_branch(item: &Item) -> String {
    let tail = &item.uid.simple().to_string()[..8];
    format!("project/{}-{tail}", item.id)
}

pub(super) fn entry(open: &Open, run: &Run, api: &str) -> Value {
    let (case, item) = (&open.case, &open.item);
    let direct = |old: &&Run| old.worked() && (run.kind != Kind::Skip || old.agent().is_some());
    let mut worked = past(case, run).filter(direct);
    let earlier = worked.clone().map(
        |old| json!({"attempt": case.round(old), "outcome": old.outcome, "failures": old.failures}),
    );
    let earlier: Vec<_> = earlier.collect();
    let previous = worked.next_back().map(|old| {
        json!({
            "run_id": old.id, "attempt": case.round(old), "outcome": old.outcome,
            "inputs": inputs(case, old, api), "outputs": old.outputs,
            "failures": old.failures, "handle": old.handle, "judged": earlier.len(),
        })
    });
    let mut entry = json!({
        "run_id": run.id, "handle": run.handle,
        "item": {
            "project": item.project_id, "id": item.id, "title": item.title, "repo": item.repo,
            "issue": item.issue_number, "priority": item.priority,
            "branch": item_branch(item), "closes_issue": item.closes_issue,
        },
        "instance": {"key": run.instance_key, "element": run.input.element},
        "inputs": inputs(case, run, api),
        "feedback": feedback(case, run), "previous": previous, "earlier": earlier,
    });
    if case
        .definition
        .screen_check
        .as_ref()
        .is_some_and(|gate| gate.check == run.stage_id || gate.confirm == run.stage_id)
        && let Some(request) = run.evidence.get("screen_request")
    {
        let mut request = request.clone();
        request["repo"] = json!(item.repo);
        if let Some(fields) = request.as_object_mut() {
            fields.remove("tool_digest");
        }
        if let Some(target) = request["target"].as_object_mut() {
            target.remove("reference");
        }
        entry["screen_check"] = request;
    }
    entry
}

fn split_example() -> Value {
    json!([
        {"id": "store", "title": "목록을 저장한다", "body": "할 일과 시험",
         "acceptance": [{"id": "dod-1", "text": "이슈의 기준을 번호와 글 그대로"}],
         "input": {"target_files": ["src/a.rs", "src/b.rs"], "new_files": ["src/b.rs"]}},
        {"id": "show", "title": "목록을 보여 준다", "body": "할 일과 시험",
         "acceptance": [{"id": "dod-2", "text": "이슈의 기준을 번호와 글 그대로"}],
         "input": {"target_files": ["src/c.rs"]},
         "depends_on": ["store"], "required_results": {"store": "먼저 받아야 하는 결과"}}
    ])
}

fn form(case: &Case, stage: &Stage, run: &Run, criteria: &[Criterion]) -> Value {
    if run.kind == Kind::Triage {
        return json!({"status": "ok", "pick": "retry_stage", "reason": "다시 시도할 이유"});
    }
    match &stage.part {
        Part::Maker(maker) => {
            let outputs = maker
                .outputs
                .iter()
                .map(|(name, kind)| {
                    let value = match kind {
                        OutputKind::Commit => json!("0".repeat(40)),
                        OutputKind::File => json!(format!("sha256:{}", "0".repeat(64))),
                        OutputKind::Data if name == ITEMS && stage.splits() => split_example(),
                        OutputKind::Data => json!([{"key": "example"}]),
                    };
                    (name.clone(), value)
                })
                .collect::<Map<_, _>>();
            match maker.candidates.unwrap_or(1) {
                1 => json!({"status": "ok", "outputs": outputs}),
                _ => json!({"status": "ok", "candidates": [{"outputs": outputs}]}),
            }
        }
        Part::Judge(judge) => {
            let measures = judge
                .pass
                .iter()
                .map(|gate| (gate.measure.clone(), gate.value.clone()))
                .collect::<Map<_, _>>();
            let marks: Vec<_> = criteria
                .iter()
                .filter(|_| judge.criteria.is_some())
                .map(|by| json!({"id": by.id, "pass": true}))
                .collect();
            let mut report = json!({"measures": measures, "criteria": marks});
            if case.definition.by_draft(stage) {
                let drafts = run
                    .input
                    .candidates
                    .iter()
                    .map(|name| (name.clone(), report.clone()))
                    .collect::<Map<_, _>>();
                report = json!({"candidates": drafts});
                if judge.criteria.is_some() {
                    report["pick"] = json!(run.input.candidates.first());
                    report["reason"] = json!("선택한 이유");
                }
            }
            report["status"] = json!("ok");
            report
        }
    }
}

fn verifies(stage: &Stage, run: &Run) -> bool {
    run.kind == Kind::Work
        && stage.judges().is_some()
        && stage
            .role()
            .is_some_and(|role| stage.id == "verify" || matches!(role, "verifier" | "verify"))
}

pub fn brief(open: &Open, run: &Run, api: &str) -> Value {
    let case = &open.case;
    let mut brief = entry(open, run, api);
    let stage = case.definition.stage(&run.stage_id);
    let task = stage.and_then(|stage| match &stage.run {
        _ if run.kind == Kind::Triage => Some(TRIAGE),
        Work::Agent { brief, .. } => Some(brief),
        _ => None,
    });
    brief["stage"] = json!({"id": run.stage_id, "name": stage.map(|stage| &stage.name),
        "round": case.round(run), "brief": task});
    brief["item"]["body"] = json!(case.spec.body);
    brief["item"]["input"] = json!(case.spec.input);
    let mut criteria = &case.spec.acceptance;
    if let Some(Part::Judge(judge)) = stage.map(|stage| &stage.part)
        && let Some(Criteria::Listed(listed)) = &judge.criteria
    {
        brief["item"]["acceptance"] = json!(case.spec.acceptance);
        criteria = listed;
    }
    brief["criteria"] = json!(stage.map(|_| criteria));
    brief["verdicts"] = json!(verdicts(case, run));
    brief["submit"] = stage.map_or(Value::Null, |stage| form(case, stage, run, criteria));
    if run.kind == Kind::Work
        && let Some(gate) = &case.definition.screen_check
    {
        if gate.review == run.stage_id {
            brief["submit"]["screen_check"] =
                json!([{"id":"projects-board", "check":"실제 확인할 화면과 볼 것"}]);
            brief["screen_guide"] = json!(
                "docs/dev-instance-scenarios.md의 SCREEN_CHECK 목록에서 바뀐 화면과 볼 것을 각각 고르세요. 확인 대상이 정말 없을 때만 screen_check에 []를 내세요. 새 화면의 ID는 new-로 시작합니다."
            );
        } else if gate.confirm == run.stage_id {
            let request = &brief["screen_check"];
            let items: Vec<_> = request["items"].as_array().into_iter().flatten().map(|item| json!({
                "id": item["id"], "status": "unverified", "observed_at": case.now,
                "observation": "시험 서버에서 실제로 본 것을 적으세요.", "evidence": {"kind":"none"}
            })).collect();
            let result = json!({"version":1, "review_run":request["review_run"], "manifest":request["manifest"],
                "repo":request["repo"], "land_run":request["target"]["land_run"], "pr":request["target"]["pr"],
                "head":request["target"]["head"], "check_run":request["check_run"], "instance":"실제 시험 인스턴스",
                "source":request["source"], "items":items});
            brief["submit"]["screen_results"] = result;
            brief["screen_guide"] = json!(
                "정확한 착지 시험 결과를 확인하세요. 직접 확인한 항목만 passed로 제출하고 근거는 text 또는 artifact 해시로 적으세요. 확인하지 못했다면 기존 pending/needs_decision을 쓰세요."
            );
        }
    }
    let maker = stage.and_then(|stage| match &stage.part {
        Part::Maker(maker) => Some(maker),
        Part::Judge(_) => None,
    });
    brief["submit_guide"] = json!({
        "example": "submit은 형식 예시입니다. 실제 산출물의 해시와 데이터, 측정값, 판정, 선택 이유로 바꿔 제출하세요.",
        "outputs": maker.map(|maker| &maker.outputs),
        "max_candidates": maker.and_then(|maker| maker.candidates),
        "failure_classes": stage.map(|stage| stage.on_fail.keys().collect::<Vec<_>>()),
    });
    brief["submit_other"] = json!([
        {"status": "pending", "check_after_s": 600, "reason": "자동으로 다시 확인할 때까지 기다리는 이유"},
        {"status": "needs_decision", "question": "사람에게 물을 것",
         "options": [{"key": "a", "label": "첫째", "detail": "첫째를 고르면 일어나는 일"},
            {"key": "b", "label": "둘째", "detail": "둘째를 고르면 일어나는 일"}]},
    ]);
    brief["submit_waiting"] = json!(
        "사람의 답변, 승인, 기기 연결이나 사람이 처리할 시각을 기다릴 때는 needs_decision으로 묻고 pending으로 미루지 마세요. 기기 잠금 해제 요청은 owner_device를 true로 적고, 잠금을 풀고 계속하는 선택지의 key는 go로 쓰세요."
    );
    if stage.is_some_and(|stage| verifies(stage, run)) {
        brief["verification"] = json!({
            "setup": "각 완료 기준에 필요한 상황을 허용된 시험 환경과 시험 자료로 직접 만드세요. 입력 결과물을 실제로 실행하고 만든 조건, 조작, 예상과 관찰 결과를 기준별 reason에 적으세요. 실제로 관찰한 불일치만 실패로 내세요.",
            "blocked": {
                "status": "needs_decision",
                "question": "어떤 상황을 만들려고 무엇을 했고, 무엇이 없어 확인할 수 없나요? 준비하거나 다른 확인 방법을 지정해 주세요.",
                "options": [
                    {"key":"retry","label":"준비 후 다시 확인","detail":"필요한 조건을 갖춘 뒤 같은 결과물을 다시 확인해요."},
                    {"key":"alternative","label":"다른 방법으로 확인","detail":"답변에 적은 방법으로 같은 결과물을 확인해요."}
                ]
            }
        });
    }
    brief["submit_risk_tier"] = json!(
        "분류된 작업이면 결과 JSON 최상위에 risk_tier를 risk-low나 risk-mid로 적고, 미분류면 뺍니다."
    );
    if run.kind == Kind::Triage {
        let watched = case
            .runs
            .iter()
            .filter(|by| by.beside(run) && by.id != run.id);
        let history = watched.map(|by| {
            json!({"run_id": by.id, "kind": by.kind, "state": by.state, "outcome": by.outcome,
                "why": reasons(case, by), "error": by.evidence["error"],
                "exception": by.evidence["exception"], "reserved_at": by.reserved_at})
        });
        brief["history"] = history.collect();
    }
    if run.kind == Kind::Triage || run.executor == Executor::Decision {
        brief["why"] = json!(reasons(case, run));
    }
    brief
}

pub fn safe_cloud_text(text: &str) -> bool {
    use crate::utils::redact::{contains_registered_secret, redact_known_secrets};
    !crate::domain::tool_summary::contains_credentials(text)
        && !contains_registered_secret(text)
        && redact_known_secrets(text) == text
}

pub fn holds_secret_value(text: &str) -> bool {
    use crate::utils::redact::contains_registered_secret;
    use regex::Regex;
    use std::sync::LazyLock;
    static KEY_OR_LOGIN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----|(?i)\b[a-z][a-z0-9+.-]*://[^\s/:@'"<>]*:[^\s/@'"<>{$][^\s/@'"<>]*@"#)
            .expect("secret value pattern")
    });
    static GAP: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\\[nrt]|[^A-Za-z0-9_.-]+").expect("word gap pattern"));
    contains_registered_secret(text)
        || KEY_OR_LOGIN.is_match(text)
        || GAP.split(text).any(|word| {
            word.len() >= 20
                && word.bytes().any(|byte| byte.is_ascii_digit())
                && crate::domain::tool_summary::redact_token_prefixes(word).starts_with("***")
        })
}

pub(super) fn public_cloud_text(text: &str) -> bool {
    use regex::Regex;
    use std::sync::LazyLock;
    static ADDRESS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\blocalhost\b|\b[\w-]+\.(?:local|lan|internal|corp|intranet|home\.arpa)\b|(?:\d{1,3}\.){3}\d{1,3}|\[[0-9a-f:]+\]|\b[0-9a-f]{1,4}::[0-9a-f:]*|\b[a-z][a-z0-9_-]*:\d{2,5}\b|(?:^|[\s\x22\x27\x60])(?:~/|/home/|/Users/|/tmp/|/var/|/etc/|[A-Za-z]:\\)").expect("cloud address pattern")
    });
    static URL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)[a-z][a-z0-9+.-]*://[^\s<>"'`]+"#).expect("cloud URL pattern")
    });
    safe_cloud_text(text)
        && !ADDRESS.is_match(text)
        && URL.find_iter(text).all(|found| {
            url::Url::parse(found.as_str()).ok().is_some_and(|parsed| {
                parsed.scheme() == "https"
                    && parsed.host_str() == Some("github.com")
                    && parsed.username().is_empty()
                    && parsed.password().is_none()
                    && parsed.port().is_none()
            })
        })
}

fn cloud_value(value: &Value) -> bool {
    match value {
        Value::String(s) => public_cloud_text(s),
        Value::Array(v) => v.iter().all(cloud_value),
        Value::Object(m) => m
            .iter()
            .all(|(k, v)| public_cloud_text(k) && cloud_value(v)),
        _ => true,
    }
}

fn no_extra_input(value: &Value) -> bool {
    value.is_null() || value.as_object().is_some_and(Map::is_empty)
}

fn reviewed_cloud_failure(case: &Case, stage: &Stage, written: &Value) -> Option<Vec<String>> {
    use crate::domain::pipeline::{Failure, State};
    let failure: Failure = serde_json::from_value(written.clone()).ok()?;
    let source = case.runs.iter().find(|old| Some(old.id) == failure.from)?;
    let review = case.definition.stage(&source.stage_id)?;
    let report = &source.verdict.as_ref()?.report;
    let targets = source.input.refs.iter().any(|reference| {
        reference.stage == stage.id
            && case.runs.iter().any(|held| {
                held.id == reference.run_id
                    && held.stage_id == stage.id
                    && held.failures.iter().flatten().any(|f| f == &failure)
            })
    });
    if source.kind != Kind::Work
        || source.agent().is_none()
        || !matches!(review.run, Work::Agent { .. })
        || review.judges() != Some(stage.id.as_str())
        || review.on_fail.get(&failure.class) != Some(&stage.id)
        || source.pipeline_revision_id != case.revision_id
        || source.state != State::Settled
        || !source.ended(Outcome::Failed)
        || source.started_at.is_none()
        || !matches!(report["status"].as_str(), Some("ok" | "failed"))
        || source.input.ask.is_some()
        || !source.evidence["say"].is_null()
        || !source.evidence["brief_trial"].is_null()
        || !source.evidence["lane_role"].is_null()
        || !source.evidence["asked"].is_null() && source.evidence["asked"] != false
        || !source.failures.iter().flatten().any(|f| f == &failure)
        || !targets
    {
        return None;
    }
    Some(failure.reasons)
}

pub fn cloud_request(
    open: &Open,
    stage: &Stage,
    by: &Candidate,
    cloud: &CloudConfig,
    run: Option<&Run>,
) -> Option<Value> {
    let (case, item) = (&open.case, &open.item);
    let repo = item.repo.as_ref()?;
    let issue = item.issue_number.filter(|n| *n > 0)?;
    let Work::Agent { brief, .. } = &stage.run else {
        return None;
    };
    let Part::Maker(maker) = &stage.part else {
        return None;
    };
    let (output, kind) = maker.outputs.first_key_value()?;
    if open.project.private
        || item.eval.is_some()
        || by.provider != cloud.provider
        || !cloud.allows_repo(repo)
        || !cloud.stages.contains(&stage.id)
        || !stage.implements()
        || !stage.timeout_min.is_some_and(|n| n > 0)
        || stage.resource.is_some()
        || maker.outputs.len() != 1
        || *kind != OutputKind::Commit
        || maker.each.is_some()
        || maker.candidates.unwrap_or(1) != 1
        || !no_extra_input(&item.spec.input)
        || !no_extra_input(&case.spec.input)
    {
        return None;
    }
    if case.runs.iter().any(|old| {
        old.executor == Executor::Decision && (old.started_at.is_some() || old.verdict.is_some())
            || old.verdict.as_ref().is_some_and(|v| v.comment.is_some())
            || old.revoked_at.is_some()
            || !old.evidence["say"].is_null()
            || old.ended(Outcome::Rejected)
                && old.failures.iter().flatten().any(|f| f.from.is_none())
    }) {
        return None;
    }
    let valid_commit = |ref_: &crate::domain::pipeline::Ref| {
        ref_.hash.len() == 40
            && ref_.hash.bytes().all(|b| b.is_ascii_hexdigit())
            && case
                .runs
                .iter()
                .find(|old| old.id == ref_.run_id)
                .is_some_and(|old| {
                    old.outputs.iter().flatten().any(|draft| {
                        draft
                            .outputs
                            .get(&ref_.output)
                            .is_some_and(|a| a.kind == OutputKind::Commit && a.hash == ref_.hash)
                    })
                })
    };
    if let Some(run) = run {
        if run.kind != Kind::Work || run.stage_id != stage.id || run.agent() != Some(by)
            || !run.instance_key.is_empty() || run.input.element.is_some() || run.input.ask.is_some()
            || !run.input.candidates.is_empty() || run.input.refs.len() > 1
            || !run.input.refs.iter().all(valid_commit) || !run.evidence["say"].is_null()
            || !run.evidence["brief_trial"].is_null()
        {
            return None;
        }
    } else if stage.needs.len() > 1 || !stage.needs.iter().all(|id| {
        case.definition.stage(id).is_some_and(|stage| {
            matches!(&stage.part, Part::Maker(maker)
                if maker.outputs.len() == 1 && maker.outputs.values().all(|k| *k == OutputKind::Commit))
        })
    }) {
        return None;
    }
    for old in case.runs.iter().filter(|old| {
        old.stage_id == stage.id && old.kind == Kind::Work && !old.ended(Outcome::Errored)
    }) {
        for failure in old.failures.iter().flatten() {
            reviewed_cloud_failure(case, stage, &json!(failure))?;
        }
    }
    let previous = match run {
        Some(run) => feedback(case, run),
        None => case
            .runs
            .iter()
            .filter(|old| old.stage_id == stage.id && old.worked() && !old.ended(Outcome::Errored))
            .flat_map(|old| old.failures.iter().flatten())
            .map(|f| json!(f))
            .collect(),
    };
    let mut reasons = Vec::new();
    for failure in &previous {
        reasons.extend(reviewed_cloud_failure(case, stage, failure)?);
    }
    let request = json!({
        "repo": repo,
        "issue": issue,
        "title": item.title,
        "body": case.spec.body,
        "acceptance": case.spec.acceptance,
        "stage": stage.id,
        "brief": brief,
        "feedback": reasons,
        "provider": by.provider,
        "model": by.model,
        "effort": by.effort,
        "output": output,
        "report": {"status":"ok", "outputs": {(output):"0".repeat(40)}},
    });
    let serialized = request.to_string();
    let has_token = run
        .into_iter()
        .chain(case.runs.iter())
        .filter_map(|r| r.evidence["token"].as_str())
        .any(|token| !token.is_empty() && serialized.contains(token));
    (!has_token
        && serialized.len() <= 128 * 1024
        && safe_cloud_text(&serialized)
        && cloud_value(&request))
    .then_some(request)
}

pub(super) fn prompt(open: &Open, run: &Run, agent: &str) -> String {
    let say = run.evidence["say"].as_str();
    if let Some(role) = open.case.spec.input["lane"]["role"].as_str() {
        let task = say.unwrap_or(&open.case.spec.body);
        return format!(
            "{role} 레인입니다. 사용자를 추가하거나 멘션하지 마세요.\n\n{task}\n\n결과는 파일 경로 대신 첫 줄 표지를 포함한 전문을 최종 답변으로 보내세요."
        );
    }
    let stage = open.case.definition.stage(&run.stage_id);
    let several = open.workspace().is_some_and(|by| by.nodes.len() > 1);
    let push = if run.kind == Kind::Work && several && stage.is_some_and(Stage::commits) {
        format!(
            "\n다음 단계가 다른 컴퓨터에서 이어받을 수 있게, 결과를 내기 전에 커밋을 `git push origin HEAD:refs/heads/{}`로 올리세요.\n",
            item_branch(&open.item)
        )
    } else {
        String::new()
    };
    let (id, token) = (run.id, run.evidence["token"].as_str().unwrap_or_default());
    let round = open.case.round(run);
    let head = say.unwrap_or("프로젝트 엔진이 맡긴 일입니다.");
    let setup = if run.kind == Kind::Work && stage.is_some_and(Stage::splits) {
        "\n한 사람이 한 번에 끝내기 어려운 일감이면 items에 작은 일감 2~10개의 목록을 내세요. 이슈의 완료 기준은 번호와 글을 그대로 옮겨 일감 하나에만 넣으세요. 나눌 필요가 없으면 items에 []를 내세요. 이미 배포한 기준을 다시 맡기면 그 일감의 input.repeat_reason에 앞 고침이 모자랐던 이유를 적으세요.\n"
    } else if stage.is_some_and(|stage| verifies(stage, run)) {
        "\nverification.setup에 따라 확인할 상황을 직접 만드세요. 만들 수 없으면 실패나 구현 반송으로 처리하지 말고 verification.blocked의 question에 실제 이유를 넣어 제출하세요.\n"
    } else {
        ""
    };
    format!(
        "{head}\n\n{} ({round}회차)\n{setup}{push}\n\
         1. `agentdesk project run show {id}`로 할 일, 완료 기준, 입력, 떨어진 이유, 제출 형식을 읽으세요.\n\
         2. 파일 산출물은 `agentdesk project artifact put --agent {agent} <파일>`로 올리고 받은 해시를 적으세요.\n\
         3. 끝나면 결과 JSON을 `agentdesk project run submit {id} --agent {agent} --token {token} <JSON 파일>`로 내세요.\n\n\
         제출해야 끝난 것으로 봅니다. 거절되면 이유를 읽고 고쳐서 다시 내세요.",
        label(open, run)
    )
}

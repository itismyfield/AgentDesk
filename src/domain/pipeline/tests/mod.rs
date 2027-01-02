use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::*;

mod definition;
mod rules;
mod simulation;

const FLOWS: [(&str, &str, &str); 3] = [
    (
        "code",
        "agentdesk",
        include_str!("../../../../tests/fixtures/pipeline/code.yaml"),
    ),
    (
        "concept_art",
        "cookingheart",
        include_str!("../../../../tests/fixtures/pipeline/concept_art.yaml"),
    ),
    (
        "youtube_video",
        "daily",
        include_str!("../../../../tests/fixtures/pipeline/youtube_video.yaml"),
    ),
];

fn screen_code_source() -> Value {
    let mut source = yaml(FLOWS[0].2);
    source["screen_check"] =
        json!({"review":"review", "check":"devverify", "confirm":"screen_confirm"});
    let stages = source["stages"].as_array_mut().unwrap();
    for stage in stages.iter_mut() {
        if matches!(stage["id"].as_str(), Some("implement" | "land" | "merge")) {
            stage["optional"] = json!(false);
        }
        if stage["id"] == "devverify" {
            stage["needs"] = json!(["pre_devverify", "review"]);
        }
    }
    stages.push(json!({"id":"screen_confirm", "name":"화면 검증", "judges":"land",
        "needs":["review","devverify"], "run":{"agent":"verifier","brief":"실제 화면 근거를 확인한다"},
        "criteria":[{"id":"observed","text":"화면을 확인했다"}], "on_fail":"implement"}));
    source
}

fn yaml(text: &str) -> Value {
    serde_yaml::from_str(text).unwrap()
}

fn resources() -> BTreeMap<String, u32> {
    let config = yaml(include_str!(
        "../../../../tests/fixtures/pipeline/workspaces.yaml"
    ));
    serde_json::from_value(config["projects"]["resources"].clone()).unwrap()
}

fn tools(workspace: &str) -> BTreeMap<String, Tool> {
    let config = yaml(include_str!(
        "../../../../tests/fixtures/pipeline/workspaces.yaml"
    ));
    serde_json::from_value(config["workspaces"][workspace]["tools"].clone()).unwrap()
}

fn merge(target: &mut Value, patch: Value) {
    let Value::Object(patch) = patch else {
        *target = patch;
        return;
    };
    for (key, value) in patch {
        if value.is_null() {
            target.as_object_mut().unwrap().remove(&key);
        } else {
            merge(&mut target[key.as_str()], value);
        }
    }
}

fn scene(key: &str, picture: &str) -> Value {
    json!({"key": key, "seconds": 8, "picture": picture, "line": "대사"})
}

fn hashes(run: &Run) -> Vec<&str> {
    let drafts = run.outputs.iter().flatten();
    let made = drafts.flat_map(|draft| draft.outputs.values());
    made.map(|artifact| &*artifact.hash).collect()
}

type Load = fn(&Stage, &str, &Candidate) -> Result<usize, WaitReason>;

struct Flow {
    source: Value,
    load: Load,
    case: Case,
    made: usize,
    scenes: Value,
    rng: StdRng,
    seen: usize,
}

impl Flow {
    fn new(name: &str, seed: u64) -> Self {
        let (_, workspace, text) = FLOWS.iter().find(|flow| flow.0 == name).unwrap();
        let mut flow = Self::of(yaml(text), workspace, seed);
        if name == "code" {
            flow.case.level = Some("high".into());
        }
        flow
    }

    fn of(source: Value, workspace: &str, seed: u64) -> Self {
        let case = Case {
            definition: Definition::parse(&source).unwrap(),
            tools: tools(workspace),
            item_uid: Uuid::from_u128(1),
            revision_id: Uuid::from_u128(2),
            control_epoch: 1,
            level: None,
            spec: Spec {
                body: "본문".to_owned(),
                acceptance: serde_json::from_value(json!([{"id": "done", "text": "된다"}]))
                    .unwrap(),
                ..Spec::default()
            },
            cap_usd: None,
            paid_cap_usd: None,
            runs: Vec::new(),
            merged: Vec::new(),
            now: DateTime::<Utc>::UNIX_EPOCH,
        };
        Self {
            source,
            load: |_, _, _| Ok(0),
            case,
            made: 0,
            scenes: json!([scene("s01", "a"), scene("s02", "b"), scene("s03", "c")]),
            rng: StdRng::seed_from_u64(seed),
            seen: 0,
        }
    }

    fn stage(&self, id: &str) -> &Value {
        let mut stages = self.source["stages"].as_array().unwrap().iter();
        stages.find(|stage| stage["id"] == id).unwrap()
    }

    fn judges(&self, id: &str) -> Vec<&str> {
        let stages = self.source["stages"].as_array().unwrap().iter();
        let judges = stages.filter(|stage| stage["judges"] == id);
        judges.map(|stage| stage["id"].as_str().unwrap()).collect()
    }

    fn run(&self, id: Uuid) -> &Run {
        self.case.runs.iter().find(|run| run.id == id).unwrap()
    }

    fn at(&self, stage: &str, key: &str) -> Vec<&Run> {
        let runs = self.case.runs.iter();
        runs.filter(|run| run.at(stage, key)).collect()
    }

    fn works(&self, place: &str) -> usize {
        let (stage, key) = split(place);
        let idle = [
            Some(Outcome::Superseded),
            Some(Outcome::Cancelled),
            Some(Outcome::NotStarted),
        ];
        let runs = self.at(stage, key).into_iter();
        runs.filter(|run| run.kind == Kind::Work && !idle.contains(&run.outcome))
            .count()
    }

    fn asks(&self, stage: &str) -> usize {
        let asked =
            |run: &&Run| run.stage_id == stage && matches!(run.kind, Kind::Limit | Kind::Ask);
        self.case.runs.iter().filter(asked).count()
    }

    fn open(&self) -> Vec<Uuid> {
        let open = self.case.runs.iter().filter(|run| run.open());
        open.map(|run| run.id).collect()
    }

    fn only(&self, place: &str) -> Uuid {
        let (stage, key) = split(place);
        let open: Vec<_> = (self.at(stage, key).into_iter())
            .filter(|run| run.open())
            .collect();
        assert_eq!(open.len(), 1, "{place}: {:?}", self.trace());
        open[0].id
    }

    fn lineage(&self, run: &Run) -> Vec<&Run> {
        let mut found: Vec<&Run> = Vec::new();
        let mut left: Vec<Uuid> = run.input.refs.iter().map(|r| r.run_id).collect();
        while let Some(id) = left.pop() {
            if found.iter().all(|run| run.id != id) {
                let run = self.run(id);
                left.extend(run.input.refs.iter().map(|r| r.run_id));
                found.push(run);
            }
        }
        found
    }

    fn trace(&self) -> Vec<String> {
        let runs = self.case.runs.iter();
        runs.map(|run| {
            let (stage, key) = (&run.stage_id, &run.instance_key);
            let (kind, attempt) = (run.kind, run.attempt);
            format!(
                "{stage}[{key}]#{attempt} {kind:?} {:?} {:?}",
                run.state, run.outcome
            )
        })
        .collect()
    }

    fn hash(&mut self) -> String {
        self.made += 1;
        digest(&self.made)
    }

    fn redraw(&mut self) {
        let picture = self.hash();
        self.scenes = json!([scene("s01", "a"), scene("s02", &picture), scene("s04", "d")]);
    }

    fn outputs(&mut self, stage: &str) -> Value {
        let mut outputs = Map::new();
        for (name, kind) in self.stage(stage)["outputs"].clone().as_object().unwrap() {
            let hash = self.hash();
            let value = match kind.as_str().unwrap() {
                "commit" => json!(hash[..40]),
                "file" => json!(format!("sha256:{hash}")),
                _ if name == "scenes" => self.scenes.clone(),
                _ => json!({"serial": self.made}),
            };
            outputs.insert(name.clone(), value);
        }
        json!(outputs)
    }

    fn criteria(&self, stage: &Value) -> Vec<Value> {
        let listed = stage["criteria"].as_array().cloned();
        listed.unwrap_or_else(|| json!(self.case.spec.acceptance).as_array().unwrap().clone())
    }

    fn marks(&self, stage: &Value, pass: bool) -> Value {
        if stage["run"]["tool"].is_null() {
            let criteria = self.criteria(stage).into_iter().enumerate();
            let findings = criteria.map(|(index, criterion)| {
                let pass = pass || index > 0;
                json!({"id": criterion["id"], "pass": pass, "reason": "근거"})
            });
            return json!({"criteria": findings.collect::<Vec<_>>()});
        }
        let mut measures = Map::new();
        for gate in stage["pass"].as_array().unwrap() {
            let miss = match (gate["op"].as_str().unwrap(), gate["value"].as_f64()) {
                (">=", Some(line)) => json!(line - 1.0),
                (_, Some(line)) => json!(line + 1.0),
                _ => json!(!gate["value"].as_bool().unwrap()),
            };
            let value = if pass { gate["value"].clone() } else { miss };
            measures.insert(gate["measure"].as_str().unwrap().to_owned(), value);
        }
        json!({"measures": measures})
    }

    fn good(&mut self, id: Uuid) -> Value {
        let run = self.run(id).clone();
        let stage = self.stage(&run.stage_id).clone();
        if run.kind == Kind::Skip {
            let turns = self.works(&run.stage_id);
            let passed = self.at(&run.stage_id, &run.instance_key);
            let passed = passed
                .iter()
                .any(|run| run.outcome == Some(Outcome::Passed));
            return json!({"status": "ok", "measures": {"skip": passed || turns >= 2}});
        }
        if run.kind == Kind::Triage {
            return json!({"status": "ok", "pick": "retry_stage"});
        }
        let count = stage["candidates"].as_u64().unwrap_or(1);
        if stage["judges"].is_null() && count > 1 {
            let mut drafts = Vec::new();
            for _ in 0..count {
                drafts.push(json!({"outputs": self.outputs(&run.stage_id)}));
            }
            return json!({"status": "ok", "candidates": drafts});
        }
        if stage["judges"].is_null() {
            return json!({"status": "ok", "outputs": self.outputs(&run.stage_id)});
        }
        self.judged(id, |_| true, json!([]))
    }

    fn judged(&self, id: Uuid, pass: impl Fn(&str) -> bool, failures: Value) -> Value {
        let run = self.run(id);
        let stage = self.stage(&run.stage_id);
        let judged = self.stage(stage["judges"].as_str().unwrap());
        let names = &run.input.candidates;
        let mut report = if judged["candidates"].is_null() {
            self.marks(stage, names.iter().all(|name| pass(name)))
        } else {
            let marks = names
                .iter()
                .map(|name| (name.clone(), self.marks(stage, pass(name))));
            json!({"candidates": marks.collect::<BTreeMap<_, _>>()})
        };
        let pick = names.iter().find(|name| pass(name));
        if !judged["candidates"].is_null() && stage["run"]["tool"].is_null() {
            report["pick"] = json!(pick);
            report["reason"] = json!("가장 낫다");
        }
        report["status"] = json!("ok");
        report["failures"] = failures;
        report
    }

    fn bad(&self, id: Uuid, class: &str, keys: &[&str]) -> Value {
        let failures = json!([{"class": class, "keys": keys, "reasons": ["틀렸다"]}]);
        if self.stage(&self.run(id).stage_id)["judges"].is_null() {
            return json!({"status": "failed", "failures": failures});
        }
        self.judged(id, |_| false, failures)
    }

    fn settle(&mut self, id: Uuid, report: Value) -> Result<bool, Refusal> {
        self.case.settle(id, &report)
    }

    fn pass(&mut self, place: &str) {
        let id = self.only(place);
        let report = self.good(id);
        assert_eq!(self.settle(id, report), Ok(true));
        self.plan();
    }

    fn miss(&mut self, place: &str, class: &str, keys: &[&str]) {
        let id = self.only(place);
        let report = self.bad(id, class, keys);
        assert_eq!(self.settle(id, report), Ok(true));
        self.plan();
    }

    fn choose(&mut self, place: &str, choice: &str) {
        let id = self.only(place);
        assert_eq!(self.case.choose(id, choice, None), Ok(true));
        self.plan();
    }

    fn plan(&mut self) -> Plan {
        self.case.now += Duration::minutes(1);
        let plan = self.case.plan(&Desk {
            only: None,
            seat: true,
            tools_allowed: true,
            files_available: true,
            repeat: None,
            released: false,
            load: &self.load,
            pick: None,
        });
        self.check(&plan);
        for run in &mut self.case.runs {
            if run.state == State::Reserved && run.executor != Executor::Decision {
                run.state = State::Started;
                run.started_at = Some(self.case.now);
            }
        }
        plan
    }

    fn check(&mut self, plan: &Plan) {
        let trace = self.trace();
        let mut open = BTreeSet::new();
        let mut results = BTreeSet::new();
        for run in &self.case.runs {
            let place = (&run.stage_id, &run.instance_key);
            let beside = run.kind == Kind::Triage;
            assert!(!run.open() || open.insert((place, beside)), "I1 {trace:#?}");
            assert_eq!(beside, run.target_run_id.is_some(), "{trace:#?}");
            assert_eq!(run.open(), run.outcome.is_none(), "{trace:#?}");
            let working = run.open() && !plan.cancel.contains(&run.id);
            let alive = working || run.outcome == Some(Outcome::Passed);
            let kept = run.revoked_at.is_none() && (alive || run.accepted_by.is_some());
            if kept && matches!(run.kind, Kind::Work | Kind::Skip) {
                assert!(results.insert((place, &run.input_digest)), "I2 {trace:#?}");
            }
            for failure in run.failures.iter().flatten() {
                let from = failure.from.filter(|from| *from != run.id);
                let judge = from.map(|from| self.run(from));
                if let Some(judge) = judge.filter(|judge| judge.kind == Kind::Work) {
                    let same = |seen: &Run| {
                        seen.at(&run.stage_id, &run.instance_key) && hashes(seen) == hashes(run)
                    };
                    let seen = self.lineage(judge).into_iter().any(same);
                    assert!(same(judge) || seen, "I13 {trace:#?}");
                }
            }
        }
        let ended = matches!(plan.status, ItemStatus::Done | ItemStatus::Failed);
        let waits = !open.is_empty() || !plan.waiting.is_empty();
        assert!(ended || waits, "I5 {trace:#?}");
        let stuck = plan
            .waiting
            .iter()
            .any(|waiting| waiting.reason == WaitReason::Stuck);
        assert!(!stuck, "I5 {trace:#?}");
        for (index, run) in self.case.runs.iter().enumerate().skip(self.seen) {
            if matches!(run.kind, Kind::Work | Kind::Skip) {
                self.check_start(run, &trace);
                self.check_limit(run, &self.case.runs[..index], &trace);
            }
        }
        self.seen = self.case.runs.len();
    }

    fn target<'a>(&self, stage: &'a Value, class: &str) -> &'a str {
        let written = &stage["on_fail"];
        let target = written[class].as_str().or(written.as_str());
        let judged = stage["judges"].as_str().or(stage["id"].as_str());
        target.or(judged).unwrap()
    }

    fn check_limit(&self, run: &Run, before: &[Run], trace: &[String]) {
        let stage = self.stage(&run.stage_id);
        let restarts = |by: &Run| {
            let ask = by.input.ask.clone().unwrap_or_default();
            let mut targets = ask.targets.into_iter().flatten();
            let retried = by.kind == Kind::Limit && by.beside(run) && by.chose("retry");
            let remade = by.chose("remake") && targets.any(|id| self.run(id).beside(run));
            by.outcome == Some(Outcome::Granted) && (retried || remade)
        };
        let since = before.iter().rposition(restarts).unwrap_or(0);
        let sent_back = before.iter().filter(|old| {
            let mut failures = old.failures.iter().flatten();
            let asked = old.ended(Outcome::Failed) || failures.any(|by| by.from.is_none());
            old.beside(run) && asked
        });
        let restarts = sent_back.filter_map(|old| old.verdict.as_ref());
        let restarts = restarts.flat_map(|verdict| &verdict.restarts);
        let redone = restarts.map(|(.., attempt)| *attempt).max().unwrap_or(0);
        let mut rounds: BTreeMap<&str, u64> = BTreeMap::new();
        let counted = |old: &&Run| old.beside(run) && old.attempt > redone;
        for old in before[since..].iter().filter(counted) {
            let judged = old.failures.iter().flatten().filter(|by| by.from.is_some());
            let counted = judged.filter(|by| {
                let own = self.target(stage, &by.class) == run.stage_id;
                let missed = old.ended(Outcome::Rejected) || own && old.ended(Outcome::Failed);
                missed && old.input_digest == run.input_digest
            });
            let classes: BTreeSet<_> = counted.map(|by| &*by.class).collect();
            for class in classes {
                *rounds.entry(class).or_default() += 1;
            }
        }
        let limit = &stage["limit"];
        for (class, count) in rounds {
            let named = limit[class].as_u64().or(limit["default"].as_u64());
            let most = named.or(limit.as_u64()).unwrap_or(3);
            assert!(count < most, "I6 {class} {count} {trace:#?}");
        }
    }

    fn check_start(&self, run: &Run, trace: &[String]) {
        let stage = self.stage(&run.stage_id);
        for need in stage["needs"].as_array().into_iter().flatten() {
            let need = need.as_str().unwrap();
            let maker = self.stage(need)["judges"].as_str().unwrap_or(need);
            let judges = if maker == need {
                self.judges(maker)
            } else {
                vec![need]
            };
            let refs = run.input.refs.iter().filter(|r| r.stage == maker);
            let refs: Vec<_> = refs.filter(|r| r.run_id == self.run(r.run_id).id).collect();
            let source = self.stage(maker);
            let level = self.case.level.as_deref();
            let excluded = match &source["level"] {
                Value::String(one) => Some(one.as_str()) != level,
                Value::Array(many) => !many.iter().any(|by| by.as_str() == level),
                _ => false,
            };
            let skipped = self.case.spec.skip.iter().any(|skip| skip == maker)
                || (source["optional"] == true && excluded && self.at(maker, "").is_empty());
            assert!(skipped || !refs.is_empty(), "I3 {need} {trace:#?}");
            for r in refs {
                let made = self.run(r.run_id);
                let accepted = made.accepted_by.is_some() && made.revoked_at.is_none();
                assert!(
                    accepted || made.outcome == Some(Outcome::Passed),
                    "I3 {trace:#?}"
                );
                for judge in judges.iter().filter(|_| !accepted) {
                    let mut runs = self.at(judge, &r.key).into_iter();
                    let passed = runs.any(|run| {
                        let same = |seen: &Ref| {
                            (&seen.stage, &seen.key, &seen.hash) == (&r.stage, &r.key, &r.hash)
                        };
                        run.outcome == Some(Outcome::Passed) && run.input.refs.iter().any(same)
                    });
                    let exempt = self
                        .case
                        .definition
                        .screen_check
                        .as_ref()
                        .is_some_and(|gate| {
                            gate.confirm == *judge
                                && self
                                    .case
                                    .board()
                                    .slot(judge, &r.key)
                                    .is_some_and(|slot| slot.exempt)
                        });
                    assert!(passed || exempt, "I14 {need} {judge} {trace:#?}");
                }
            }
        }
        if let (Executor::Agent(by), Some(target)) = (&run.executor, stage["judges"].as_str()) {
            let classes = stage["on_fail"].as_object();
            let mut blamed: Vec<&str> = classes
                .into_iter()
                .flatten()
                .filter_map(|(_, to)| to.as_str())
                .collect();
            blamed.extend([target].into_iter().chain(stage["on_fail"].as_str()));
            for made in self.lineage(run) {
                if let Executor::Agent(maker) = &made.executor {
                    let own = maker.subject() == by.subject() && blamed.contains(&&*made.stage_id);
                    assert!(!own, "I7 {trace:#?}");
                }
            }
        }
        if run.estimate_usd.is_some() {
            let cap = self
                .case
                .cap_usd
                .into_iter()
                .chain(self.case.paid_cap_usd)
                .reduce(f64::max);
            let started = self
                .case
                .runs
                .iter()
                .filter(|run| run.estimate_usd.is_some());
            let spent: f64 = started
                .filter_map(|run| run.cost_usd.or(run.estimate_usd))
                .sum();
            assert!(
                cap.is_some_and(|cap| spent <= cap + 1e-6),
                "I18 {cap:?} {spent} {trace:#?}"
            );
        }
    }

    fn drive(&mut self, mut act: impl FnMut(&mut Self, Uuid) -> Option<Value>) -> ItemStatus {
        for _ in 0..3_000 {
            let plan = self.plan();
            if matches!(plan.status, ItemStatus::Done | ItemStatus::Failed) {
                return plan.status;
            }
            let open = self.open();
            if open.is_empty() {
                self.case.now = plan
                    .waiting
                    .iter()
                    .filter_map(|waiting| waiting.until)
                    .min()
                    .unwrap();
                continue;
            }
            let id = open[self.rng.gen_range(0..open.len())];
            let report = act(self, id).or_else(|| {
                let decides = self.run(id).executor == Executor::Decision;
                (!decides && self.run(id).open()).then(|| self.good(id))
            });
            if let Some(report) = report {
                let settled = self.settle(id, report);
                assert_eq!(settled, Ok(true), "{:#?}", self.trace());
            } else if self.run(id).open() {
                let options = self.run(id).input.ask.clone().unwrap().options;
                let choice = options[0].key.clone().unwrap();
                assert_eq!(self.case.choose(id, &choice, None), Ok(true));
            }
        }
        panic!("끝나지 않음 {:#?}", self.trace());
    }
}

fn nth(flow: &Flow, id: Uuid, place: &str, round: usize) -> bool {
    let (stage, key) = split(place);
    let run = flow.run(id);
    run.at(stage, key) && run.kind == Kind::Work && flow.case.round(run) == round
}

fn split(place: &str) -> (&str, &str) {
    let (stage, key) = place.split_once('[').unwrap_or((place, ""));
    (stage, key.trim_end_matches(']'))
}

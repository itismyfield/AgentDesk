use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::domain::decision_options::{self, AskOption};
use crate::utils::dag::{self, DagError};

pub const BUDGET_STAGE: &str = "$budget";
pub(super) const DEFAULT_CLASS: &str = "default";
const MAX_STAGES: usize = 30;
const MAX_NEEDS: usize = 10;
const MAX_LIMIT: u32 = 10;
const MAX_ELEMENTS: usize = 100;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    pub pipeline: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_usd: Option<f64>,
    #[serde(default)]
    pub roles: BTreeMap<String, Vec<Candidate>>,
    pub stages: Vec<Stage>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Candidate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    #[serde(default = "enabled")]
    pub rework: bool,
}

impl Candidate {
    pub fn subject(&self) -> (&str, &str) {
        (self.agent.as_deref().unwrap_or("lane"), &self.provider)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Stage {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judges: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub each: Option<String>,
    pub run: Work,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub outputs: BTreeMap<String, OutputKind>,
    #[serde(default = "one")]
    pub candidates: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pass: Vec<Gate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criteria: Option<Criteria>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_fail: Option<PerClass<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<PerClass<u32>>,
    #[serde(default = "retry_or_stop")]
    pub on_limit: Vec<LimitChoice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_if: Option<ToolCall>,
    #[serde(default)]
    pub optional: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_min: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(
    untagged,
    deny_unknown_fields,
    expecting = "run must be {agent, brief}, {tool, with} or {decision: {ask, options}}"
)]
pub enum Work {
    Agent { agent: String, brief: String },
    Tool(ToolCall),
    Decision { decision: Question },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCall {
    pub tool: String,
    #[serde(default)]
    pub with: Map<String, Value>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Question {
    pub ask: String,
    pub options: Vec<Choice>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub key: String,
    pub label: String,
    pub result: ChoiceResult,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChoiceResult {
    Pass,
    Fail,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputKind {
    Commit,
    File,
    Data,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Gate {
    pub measure: String,
    pub op: Op,
    pub value: Value,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Op {
    #[serde(rename = ">=")]
    AtLeast,
    #[serde(rename = "<=")]
    AtMost,
    #[serde(rename = "==")]
    Equal,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Criteria {
    Preset(Preset),
    Listed(Vec<Criterion>),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    Acceptance,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Criterion {
    pub id: String,
    pub text: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitChoice {
    Retry,
    Accept,
    Stop,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(untagged)]
pub enum PerClass<T> {
    All(T),
    Each(BTreeMap<String, T>),
}

impl<T> PerClass<T> {
    fn values(&self) -> Vec<(&str, &T)> {
        match self {
            Self::All(value) => vec![(DEFAULT_CLASS, value)],
            Self::Each(values) => values.iter().map(|(class, v)| (&**class, v)).collect(),
        }
    }

    fn get(&self, class: &str) -> Option<&T> {
        (self.values().into_iter()).find_map(|(name, value)| (name == class).then_some(value))
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Tool {
    pub argv: Vec<String>,
    pub lane: Vec<String>,
    pub resource: Option<String>,
    pub measures: Vec<String>,
    pub fail_classes: Vec<String>,
    pub paid: Option<Price>,
    pub batch_max: Option<u32>,
    pub batch_wait_s: u32,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Price {
    pub usd: f64,
    #[serde(default)]
    pub per: Option<String>,
}

pub struct Catalog<'a> {
    pub tools: &'a BTreeMap<String, Tool>,
    pub threads: &'a BTreeSet<(String, String)>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Problem {
    pub at: String,
    pub code: &'static str,
    pub detail: String,
}

fn enabled() -> bool {
    true
}

fn one() -> u32 {
    1
}

fn retry_or_stop() -> Vec<LimitChoice> {
    vec![LimitChoice::Retry, LimitChoice::Stop]
}

pub(super) fn plain_option(key: &str, label: &str) -> AskOption {
    AskOption {
        label: label.to_owned(),
        key: Some(key.to_owned()),
        detail: String::new(),
        recommendation_percent: None,
    }
}

pub(super) fn pick_option(name: &str) -> AskOption {
    plain_option(&format!("pick-{name}"), &format!("시안 {name}"))
}

pub(super) fn elements(value: &Value) -> Option<Vec<(String, &Value)>> {
    let valid = |key: &str| {
        (1..=40).contains(&key.len())
            && key
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    let mut seen = BTreeSet::new();
    let listed = value.as_array().filter(|list| list.len() <= MAX_ELEMENTS)?;
    (listed.iter())
        .map(|element| {
            let key = element["key"]
                .as_str()
                .filter(|key| valid(key) && seen.insert(*key))?;
            Some((key.to_owned(), element))
        })
        .collect()
}

impl Stage {
    pub fn tool(&self) -> Option<&ToolCall> {
        match &self.run {
            Work::Tool(call) => Some(call),
            _ => None,
        }
    }

    pub fn role(&self) -> Option<&str> {
        match &self.run {
            Work::Agent { agent, .. } => Some(agent),
            _ => None,
        }
    }

    pub(super) fn limit(&self, class: &str) -> usize {
        let limit = self.limit.as_ref();
        limit
            .and_then(|limit| match limit {
                PerClass::All(limit) => Some(*limit),
                PerClass::Each(_) => limit.get(class).or(limit.get(DEFAULT_CLASS)).copied(),
            })
            .map_or(3, |limit| limit as usize)
    }
}

impl Definition {
    pub fn parse(value: &Value) -> Result<Self, Vec<Problem>> {
        let mut problems = Vec::new();
        let mut read = |at: String, error: Option<serde_json::Error>| {
            problems.extend(error.map(|error| Problem {
                at,
                code: "malformed",
                detail: error.to_string(),
            }));
        };
        for (index, stage) in value["stages"].as_array().into_iter().flatten().enumerate() {
            let id = stage["id"].as_str();
            let at = id.map_or_else(|| format!("stages[{index}]"), |id| format!("stages.{id}"));
            read(at, Stage::deserialize(stage).err());
        }
        for (role, candidates) in value["roles"].as_object().into_iter().flatten() {
            for (index, candidate) in candidates.as_array().into_iter().flatten().enumerate() {
                let at = format!("roles.{role}[{index}]");
                read(at, Candidate::deserialize(candidate).err());
            }
        }
        if problems.is_empty() {
            let parsed = Self::deserialize(value);
            return parsed.map_err(|error| {
                vec![Problem {
                    at: String::new(),
                    code: "malformed",
                    detail: error.to_string(),
                }]
            });
        }
        Err(problems)
    }

    pub fn stage(&self, id: &str) -> Option<&Stage> {
        self.stages.iter().find(|stage| stage.id == id)
    }

    pub(super) fn each<'a>(&'a self, stage: &'a Stage) -> Option<(&'a str, &'a str)> {
        let owner = match &stage.judges {
            Some(target) => self.stage(target)?,
            None => stage,
        };
        owner.each.as_deref()?.split_once('.')
    }

    pub(super) fn judges_of(&self, id: &str) -> impl Iterator<Item = &Stage> {
        (self.stages.iter()).filter(move |stage| stage.judges.as_deref() == Some(id))
    }

    pub(super) fn picker(&self, stage: &Stage) -> Option<&Stage> {
        let mut judges = self.judges_of(&stage.id);
        judges.find(|judge| stage.candidates > 1 && judge.tool().is_none())
    }

    pub(super) fn needs<'a>(&'a self, stage: &'a Stage) -> BTreeSet<&'a str> {
        let mut needs: BTreeSet<&str> = stage.needs.iter().map(String::as_str).collect();
        let judged = stage
            .judges
            .as_deref()
            .and_then(|target| self.stage(target));
        if let Some(judged) = judged.filter(|judged| self.picker(judged) == Some(stage)) {
            needs.extend(self.judges_of(&judged.id).map(|judge| &*judge.id));
            needs.remove(&*stage.id);
        }
        needs
    }

    pub(super) fn early<'a>(&'a self, stage: &'a Stage) -> impl Iterator<Item = &'a str> {
        (self.needs(stage).into_iter())
            .filter_map(|need| self.stage(need)?.judges.as_deref())
            .filter(|maker| stage.judges.as_deref() != Some(maker))
    }

    pub(super) fn target<'a>(&'a self, stage: &'a Stage, class: &str) -> Option<&'a str> {
        let written = stage
            .on_fail
            .as_ref()
            .and_then(|on_fail| on_fail.get(class));
        let implied = stage.judges.as_ref().unwrap_or(&stage.id);
        (written.or((class == DEFAULT_CLASS).then_some(implied))).map(String::as_str)
    }

    pub(super) fn targets<'a>(&'a self, stage: &'a Stage) -> BTreeMap<&'a str, &'a str> {
        let written = stage.on_fail.iter().flat_map(PerClass::values);
        let written = written.map(|(class, target)| (class, target.as_str()));
        (self
            .target(stage, DEFAULT_CLASS)
            .map(|target| (DEFAULT_CLASS, target))
            .into_iter())
        .chain(written)
        .collect()
    }

    pub(super) fn listed(&self, stage: &Stage, target: &str) -> bool {
        let each = self.stage(target).and_then(|target| self.each(target));
        each.is_some() && each != self.each(stage)
    }

    pub(super) fn pool(&self, role: &str, level: Option<&str>) -> Vec<&Candidate> {
        let candidates = self.roles.get(role).map(Vec::as_slice).unwrap_or_default();
        let at = |level: Option<&str>| -> Vec<&Candidate> {
            let wanted = candidates.iter().filter(|c| c.level.as_deref() == level);
            wanted.collect()
        };
        Some(at(level))
            .filter(|pool| !pool.is_empty())
            .unwrap_or_else(|| at(None))
    }

    fn nodes(&self) -> Vec<(String, Vec<String>)> {
        let mut nodes = Vec::new();
        for stage in &self.stages {
            let judged = stage.judges.iter().map(|target| format!("{target}!"));
            let mut before: BTreeSet<String> = judged.collect();
            before.extend(self.each(stage).map(|(source, _)| source.to_owned()));
            before.extend(self.needs(stage).into_iter().map(str::to_owned));
            if stage.judges.is_some() {
                nodes.push((stage.id.clone(), before.into_iter().collect()));
                continue;
            }
            let made = format!("{}!", stage.id);
            let mut cleared = BTreeSet::from([made.clone()]);
            cleared.extend(self.judges_of(&stage.id).map(|judge| judge.id.clone()));
            cleared.extend(self.early(stage).map(str::to_owned));
            nodes.push((made, before.into_iter().collect()));
            nodes.push((stage.id.clone(), cleared.into_iter().collect()));
        }
        nodes
    }

    pub(super) fn order(&self) -> Vec<String> {
        let nodes = self.nodes();
        let mut order: Vec<String> = Vec::new();
        loop {
            let listed = nodes.iter().map(|(id, needs)| (&**id, &**needs));
            let ready = dag::ready(listed, |id| order.iter().any(|done| done == id), |_| false);
            let ready: Vec<String> = ready.ready.into_iter().map(str::to_owned).collect();
            if ready.is_empty() {
                return order;
            }
            order.extend(ready);
        }
    }

    pub fn check(&self, catalog: &Catalog) -> Vec<Problem> {
        let mut check = Check {
            definition: self,
            catalog,
            problems: Vec::new(),
        };
        check.shape();
        self.stages.iter().for_each(|stage| check.stage(stage));
        for (role, candidates) in &self.roles {
            for (index, candidate) in candidates.iter().enumerate() {
                check.candidate(&format!("roles.{role}[{index}]"), candidate);
            }
        }
        if check.problems.is_empty() {
            check.graph();
        }
        check.problems
    }
}

struct Check<'a> {
    definition: &'a Definition,
    catalog: &'a Catalog<'a>,
    problems: Vec<Problem>,
}

impl Check<'_> {
    fn flag(&mut self, broken: bool, at: impl Into<String>, code: &'static str, detail: &str) {
        if broken {
            self.problems.push(Problem {
                at: at.into(),
                code,
                detail: detail.to_owned(),
            });
        }
    }

    fn shape(&mut self) {
        let definition = self.definition;
        let count = definition.stages.len();
        let sized = (1..=MAX_STAGES).contains(&count);
        self.flag(!sized, "stages", "stage_count", &count.to_string());
        let mut ids = HashMap::new();
        for stage in &definition.stages {
            let repeated = dag::insert_node(&mut ids, &stage.id).is_err();
            let at = format!("stages.{}", stage.id);
            self.flag(repeated, at, "duplicate_stage", &stage.id);
        }
        if let Some(stage) = &definition.release_after {
            let missing = definition.stage(stage).is_none();
            self.flag(missing, "release_after", "unknown_stage", stage);
        }
        let paid = |stage: &Stage| {
            let tool = stage
                .tool()
                .and_then(|call| self.catalog.tools.get(&call.tool));
            tool.is_some_and(|tool| tool.paid.is_some())
        };
        let paid = definition.stages.iter().find(|stage| paid(stage));
        let funded = definition.budget_usd.is_some_and(|usd| usd > 0.0);
        let asked = paid.map_or("budget_usd", |stage| &stage.id);
        let unfunded = !funded && (paid.is_some() || definition.budget_usd.is_some());
        self.flag(unfunded, "budget_usd", "budget_missing", asked);
    }

    fn candidate(&mut self, at: &str, candidate: &Candidate) {
        let provider = &candidate.provider;
        match (&candidate.agent, &candidate.lane) {
            (Some(agent), None) => {
                let modelled = candidate.model.as_ref().or(candidate.effort.as_ref());
                let named = modelled.map_or("", |value| value);
                self.flag(modelled.is_some(), at, "model_needs_lane", named);
                let thread = (agent.clone(), provider.clone());
                let missing = !self.catalog.threads.contains(&thread);
                self.flag(
                    missing,
                    at,
                    "agent_channel_missing",
                    &format!("{agent}/{provider}"),
                );
            }
            (None, Some(lane)) => {
                let tool = self.catalog.tools.get(lane);
                let runs = tool.is_some_and(|tool| tool.lane.contains(provider));
                self.flag(
                    !runs,
                    at,
                    "lane_provider_missing",
                    &format!("{lane}/{provider}"),
                );
            }
            _ => self.flag(true, at, "candidate_shape", "agent or lane"),
        }
    }

    fn stage(&mut self, stage: &Stage) {
        let definition = self.definition;
        let at = format!("stages.{}", stage.id);
        let plain = |id: &str| {
            let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
            (1..=64).contains(&id.len()) && id.bytes().all(word)
        };
        let reserved = stage.id.starts_with('$');
        self.flag(reserved, &at, "reserved_stage_id", &stage.id);
        self.flag(!reserved && !plain(&stage.id), &at, "stage_id", &stage.id);
        let crowded = stage.needs.len() > MAX_NEEDS;
        self.flag(crowded, format!("{at}.needs"), "too_many_needs", "");
        for (index, need) in stage.needs.iter().enumerate() {
            let at = format!("{at}.needs[{index}]");
            let repeated = stage.needs[..index].contains(need);
            self.flag(definition.stage(need).is_none(), &at, "unknown_stage", need);
            self.flag(repeated, &at, "duplicate_need", need);
        }
        if let Some(limit) = &stage.limit {
            for (class, limit) in limit.values() {
                let ranged = (1..=MAX_LIMIT).contains(limit);
                self.flag(
                    !ranged,
                    format!("{at}.limit.{class}"),
                    "limit_range",
                    &limit.to_string(),
                );
            }
        }
        match &stage.judges {
            Some(target) => self.judge(&at, stage, target),
            None => self.maker(&at, stage),
        }
        self.each(&at, stage);
        match &stage.run {
            Work::Tool(call) => self.tool(&at, stage, call),
            Work::Agent { agent, .. } => {
                let staffed = definition
                    .roles
                    .get(agent)
                    .is_some_and(|role| !role.is_empty());
                self.flag(!staffed, format!("{at}.run.agent"), "unknown_role", agent);
            }
            Work::Decision { decision } => self.decision(&at, stage, decision),
        }
        let gated = !stage.pass.is_empty() && (stage.judges.is_none() || stage.tool().is_none());
        self.flag(gated, format!("{at}.pass"), "pass_needs_tool_judge", "");
    }

    fn judge(&mut self, at: &str, stage: &Stage, target: &str) {
        let judged = self.definition.stage(target);
        self.flag(
            judged.is_none(),
            format!("{at}.judges"),
            "unknown_stage",
            target,
        );
        let nested = judged.is_some_and(|judged| judged.judges.is_some());
        self.flag(nested, format!("{at}.judges"), "judges_a_judge", target);
        self.flag(
            stage.each.is_some(),
            format!("{at}.each"),
            "judge_inherits_each",
            target,
        );
        self.flag(
            !stage.outputs.is_empty(),
            format!("{at}.outputs"),
            "judge_has_outputs",
            "",
        );
        self.flag(
            stage.candidates != 1,
            format!("{at}.candidates"),
            "candidates_range",
            "",
        );
        self.flag(
            stage.optional,
            format!("{at}.optional"),
            "optional_judge",
            "",
        );
        let accepts = stage.on_limit.contains(&LimitChoice::Accept);
        self.flag(
            accepts,
            format!("{at}.on_limit"),
            "accept_needs_outputs",
            "",
        );
        let listed = match &stage.criteria {
            Some(Criteria::Listed(listed)) => listed.as_slice(),
            _ => &[],
        };
        let ids: BTreeSet<_> = listed.iter().map(|criterion| &criterion.id).collect();
        let preset = matches!(stage.criteria, Some(Criteria::Preset(_)));
        let missing = stage.role().is_some() && !preset && listed.is_empty();
        self.flag(missing, format!("{at}.criteria"), "criteria_missing", "");
        self.flag(
            ids.len() != listed.len(),
            format!("{at}.criteria"),
            "criteria_repeated",
            "",
        );
        let unread = stage.role().is_none() && stage.criteria.is_some();
        self.flag(unread, format!("{at}.criteria"), "criteria_need_agent", "");
        if let Some(call) = &stage.skip_if {
            let tool = self.catalog.tools.get(&call.tool);
            let at = format!("{at}.skip_if");
            self.flag(tool.is_none(), &at, "unknown_tool", &call.tool);
            let silent = tool.is_some_and(|tool| !tool.measures.iter().any(|m| m == "skip"));
            self.flag(silent, &at, "skip_not_declared", &call.tool);
            let picks = judged.is_some_and(|judged| judged.candidates > 1);
            self.flag(
                picks || stage.role().is_none(),
                &at,
                "skip_needs_agent_judge",
                target,
            );
        }
    }

    fn maker(&mut self, at: &str, stage: &Stage) {
        self.flag(
            stage.outputs.is_empty(),
            format!("{at}.outputs"),
            "outputs_missing",
            "",
        );
        self.flag(
            stage.criteria.is_some(),
            format!("{at}.criteria"),
            "criteria_need_judge",
            "",
        );
        self.flag(
            stage.skip_if.is_some(),
            format!("{at}.skip_if"),
            "skip_needs_agent_judge",
            "",
        );
        let count = stage.candidates;
        let at = format!("{at}.candidates");
        self.flag(
            !(1..=3).contains(&count),
            &at,
            "candidates_range",
            &count.to_string(),
        );
        if count > 1 {
            let one_file = stage.outputs.values().eq([&OutputKind::File]);
            self.flag(!one_file, &at, "candidates_need_one_file", "");
            let judges = self.definition.judges_of(&stage.id);
            let pickers = judges.filter(|judge| judge.tool().is_none()).count();
            self.flag(
                pickers != 1,
                &at,
                "candidates_need_one_picker",
                &pickers.to_string(),
            );
        }
    }

    fn each(&mut self, at: &str, stage: &Stage) {
        let definition = self.definition;
        if let Some(each) = &stage.each {
            let source = each.split_once('.').and_then(|(source, output)| {
                let source = definition.stage(source)?;
                Some((source, source.outputs.get(output)?))
            });
            let listed = source.is_some_and(|(source, kind)| {
                *kind == OutputKind::Data && source.each.is_none() && !source.optional
            });
            self.flag(!listed, format!("{at}.each"), "each_source", each);
        }
        let near = stage.needs.iter().filter_map(|need| definition.stage(need));
        let lists: BTreeSet<_> = (near.chain([stage]))
            .filter_map(|near| definition.each(near))
            .collect();
        self.flag(lists.len() > 1, format!("{at}.each"), "each_mixed", "");
    }

    fn tool(&mut self, at: &str, stage: &Stage, call: &ToolCall) {
        let Some(tool) = self.catalog.tools.get(&call.tool) else {
            return self.flag(true, format!("{at}.run.tool"), "unknown_tool", &call.tool);
        };
        let lane = !tool.lane.is_empty();
        self.flag(
            lane,
            format!("{at}.run.tool"),
            "lane_tool_needs_role",
            &call.tool,
        );
        for (index, gate) in stage.pass.iter().enumerate() {
            let unknown = !tool.measures.contains(&gate.measure);
            self.flag(
                unknown,
                format!("{at}.pass[{index}]"),
                "unknown_measure",
                &gate.measure,
            );
        }
        for (class, _) in stage.on_fail.iter().flat_map(PerClass::values) {
            let unknown = class != DEFAULT_CLASS && !tool.fail_classes.iter().any(|c| c == class);
            self.flag(
                unknown,
                format!("{at}.on_fail.{class}"),
                "unknown_fail_class",
                class,
            );
        }
        if tool.batch_max.is_some_and(|most| most > 1) {
            for (index, need) in stage.needs.iter().enumerate() {
                let judge = self
                    .definition
                    .stage(need)
                    .is_some_and(|need| need.judges.is_some());
                self.flag(
                    judge,
                    format!("{at}.needs[{index}]"),
                    "batch_needs_passed",
                    need,
                );
            }
        }
    }

    fn decision(&mut self, at: &str, stage: &Stage, question: &Question) {
        let judged = stage
            .judges
            .as_deref()
            .and_then(|target| self.definition.stage(target));
        self.flag(
            judged.is_none(),
            format!("{at}.run.decision"),
            "decision_needs_judges",
            "",
        );
        let drafts = judged.map_or(0, |judged| judged.candidates).max(1);
        let at = format!("{at}.run.decision.options");
        let passes = question
            .options
            .iter()
            .any(|option| option.result == ChoiceResult::Pass);
        self.flag(
            passes == (drafts > 1),
            &at,
            "decision_pass_option",
            &drafts.to_string(),
        );
        let keyless = (self.definition.targets(stage).into_values())
            .any(|target| self.definition.listed(stage, target));
        self.flag(keyless, &at, "decision_cannot_name_keys", "");
        let counts = if drafts > 1 { vec![1, drafts] } else { vec![0] };
        for count in counts {
            let names = (0..count).map(|index| format!("{index:07}a"));
            let options = question.options(names.map(|name| pick_option(&name)).collect());
            let refused = decision_options::stored_options(&options).err();
            self.flag(
                refused.is_some(),
                &at,
                refused.unwrap_or_default(),
                &count.to_string(),
            );
            let long = !decision_options::fits([&question.ask, "", "", ""], &options);
            self.flag(long, &at, "decision_too_long", &question.ask);
        }
    }

    fn graph(&mut self) {
        let definition = self.definition;
        let nodes = definition.nodes();
        let mut ids = HashMap::new();
        for (id, _) in &nodes {
            let repeated = dag::insert_node(&mut ids, id).is_err();
            self.flag(repeated, format!("stages.{id}"), "duplicate_stage", id);
        }
        let listed = nodes
            .iter()
            .map(|(id, needs)| (id.as_str(), needs.as_slice()));
        if let Err(DagError::Cycle(path)) = dag::validate_dependencies(&ids, listed) {
            let path: Vec<_> = path.iter().map(|id| id.trim_end_matches('!')).collect();
            return self.flag(
                true,
                format!("stages.{}", path[0]),
                "cycle",
                &path.join(" -> "),
            );
        }
        let edges: HashMap<&str, Vec<&str>> = (nodes.iter())
            .map(|(id, needs)| (id.as_str(), needs.iter().map(String::as_str).collect()))
            .collect();
        for stage in &definition.stages {
            let upstream = dag::reachable(&stage.id, &edges);
            for (class, target) in definition.targets(stage) {
                let made = format!("{target}!");
                let back = target == stage.id || upstream.contains(&*made);
                let at = format!("stages.{}.on_fail.{class}", stage.id);
                self.flag(!back, at, "on_fail_target", target);
            }
            self.subjects(stage);
        }
    }

    fn subjects(&mut self, stage: &Stage) {
        let definition = self.definition;
        let (Some(role), Some(target)) = (stage.role(), stage.judges.as_deref()) else {
            return;
        };
        let levels: BTreeSet<Option<&str>> = (definition.roles.values().flatten())
            .map(|candidate| candidate.level.as_deref())
            .chain([None])
            .collect();
        let mut judged: BTreeSet<&str> = definition.targets(stage).into_values().collect();
        judged.insert(target);
        for level in levels {
            let subjects = |role: &str| -> BTreeSet<(&str, &str)> {
                (definition.pool(role, level).into_iter())
                    .map(Candidate::subject)
                    .collect()
            };
            let makers: Vec<_> = (judged.iter())
                .filter_map(|id| {
                    definition
                        .stage(id)
                        .filter(|made| made.judges.is_none())?
                        .role()
                })
                .map(subjects)
                .collect();
            let at = format!("stages.{}.run.agent", stage.id);
            let stuck = exhausted(subjects(role), &makers);
            self.flag(
                stuck,
                at,
                "judge_without_other_subject",
                level.unwrap_or("level 없음"),
            );
        }
    }
}

fn exhausted(judges: BTreeSet<(&str, &str)>, makers: &[BTreeSet<(&str, &str)>]) -> bool {
    let Some((first, rest)) = makers.split_first() else {
        return judges.is_empty();
    };
    judges.is_empty()
        || exhausted(judges.clone(), rest)
        || first.intersection(&judges).any(|maker| {
            let mut left = judges.clone();
            left.remove(maker);
            exhausted(left, rest)
        })
}

impl Question {
    pub(super) fn options(&self, mut options: Vec<AskOption>) -> Vec<AskOption> {
        let written = self.options.iter();
        options.extend(written.map(|choice| plain_option(&choice.key, &choice.label)));
        options
    }
}

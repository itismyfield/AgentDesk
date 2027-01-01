use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::de::{DeserializeOwned, Deserializer, Error};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::domain::decision_options::{self, AskOption};
use crate::utils::dag::{self, DagError};

pub const BUDGET_STAGE: &str = "$budget";
pub(super) const DEFAULT_CLASS: &str = "default";
const MAX_ELEMENTS: usize = 100;
const UNKNOWN: &str = "unknown_name";
const NOT_HERE: &str = "not_allowed_here";
pub(super) static RETRY_OR_STOP: [LimitChoice; 2] = [LimitChoice::Retry, LimitChoice::Stop];

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    pub pipeline: String,
    pub release_after: Option<String>,
    pub budget_usd: Option<f64>,
    #[serde(default)]
    pub roles: BTreeMap<String, Vec<Candidate>>,
    #[serde(deserialize_with = "stages")]
    pub stages: Vec<Stage>,
    #[serde(skip)]
    pub(super) order: Vec<usize>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectCandidate"))]
pub struct Candidate {
    pub agent: Option<String>,
    pub lane: Option<String>,
    pub provider: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub level: Option<String>,
    pub rework: Option<bool>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Stage {
    pub id: String,
    pub name: String,
    #[serde(default, deserialize_with = "stage_levels")]
    pub level: Option<BTreeSet<String>>,
    #[serde(default)]
    pub needs: BTreeSet<String>,
    pub run: Work,
    #[serde(default, deserialize_with = "per_class")]
    pub on_fail: BTreeMap<String, String>,
    #[serde(default, deserialize_with = "per_class")]
    pub limit: BTreeMap<String, usize>,
    pub timeout_min: Option<u32>,
    pub resource: Option<String>,
    #[serde(flatten)]
    pub part: Part,
    #[serde(skip)]
    pub(super) digest: String,
    #[serde(skip)]
    pub(super) successors: BTreeSet<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(try_from = "Map<String, Value>")]
pub enum Part {
    Maker(Maker),
    Judge(Judge),
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Maker {
    pub each: Option<String>,
    pub outputs: BTreeMap<String, OutputKind>,
    pub candidates: Option<usize>,
    #[serde(default)]
    pub on_limit: OnLimit,
    #[serde(default)]
    pub optional: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Judge {
    pub judges: String,
    #[serde(default)]
    pub pass: Vec<Gate>,
    pub criteria: Option<Criteria>,
    pub skip_if: Option<ToolCall>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(
    untagged,
    deny_unknown_fields,
    expecting = "run takes {agent, brief}, {tool, with} or {decision: {ask, options, images?}}"
)]
pub enum Work {
    Agent { agent: String, brief: String },
    Tool(ToolCall),
    Decision { decision: Question },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectToolCall"))]
pub struct ToolCall {
    pub tool: String,
    #[serde(default)]
    pub with: Map<String, Value>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Question {
    pub ask: String,
    pub options: Vec<Choice>,
    #[serde(default, deserialize_with = "listed_images")]
    pub images: Option<Vec<String>>,
}

fn listed_images<'de, D: Deserializer<'de>>(source: D) -> Result<Option<Vec<String>>, D::Error> {
    Vec::deserialize(source).map(Some)
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub key: String,
    pub label: String,
    pub detail: Option<String>,
    pub result: ChoiceResult,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ChoiceResult {
    Pass,
    Fail,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectOutputKind"))]
pub enum OutputKind {
    Commit,
    File,
    Data,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gate {
    pub measure: String,
    pub op: Op,
    pub value: Value,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub enum Op {
    #[serde(rename = ">=")]
    AtLeast,
    #[serde(rename = "<=")]
    AtMost,
    #[serde(rename = "==")]
    Equal,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Criteria {
    Acceptance,
    #[serde(untagged)]
    Listed(Vec<Criterion>),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectCriterion"))]
pub struct Criterion {
    pub id: String,
    pub text: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnLimit {
    Best,
    #[serde(untagged)]
    Choices(Vec<LimitChoice>),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum LimitChoice {
    Retry,
    Accept,
    Stop,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "PipelineTool"))]
pub struct Tool {
    pub argv: Vec<String>,
    pub resource: Option<String>,
    pub measures: Vec<String>,
    pub fail_classes: Vec<String>,
    pub paid: Option<Price>,
    pub batch_max: Option<u32>,
    pub batch_wait_s: u32,
    pub params: BTreeMap<String, Vec<Value>>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceConfig {
    pub name: String,
    pub decision_agent: String,
    pub tools_dir: String,
    #[serde(default)]
    pub nodes: Vec<String>,
    #[serde(default)]
    pub tools: BTreeMap<String, Tool>,
    #[serde(default)]
    pub pause_safe_tools: BTreeSet<String>,
    pub landing_rules: Option<LandingRules>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ops_alerts: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LandingRules {
    pub tools: BTreeSet<String>,
    pub verifier: String,
    pub input: String,
}

impl WorkspaceConfig {
    pub fn tool_hash(&self, name: &str) -> Option<String> {
        let mut tool = serde_json::to_value(self.tools.get(name)?).ok()?;
        tool.as_object_mut()?.remove("params");
        Some(digest(&(&self.tools_dir, tool)))
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "PipelinePrice"))]
pub struct Price {
    pub usd: f64,
    pub per: Option<String>,
}

pub struct Catalog<'a> {
    pub tools: &'a BTreeMap<String, Tool>,
    pub resources: &'a BTreeMap<String, u32>,
    pub threads: &'a BTreeSet<(String, String)>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Problem {
    pub at: String,
    pub code: &'static str,
    pub detail: String,
}

pub fn digest(value: &impl Serialize) -> String {
    hex::encode(Sha256::digest(json!(value).to_string()))
}

fn stages<'de, D: Deserializer<'de>>(source: D) -> Result<Vec<Stage>, D::Error> {
    let written = Vec::<Value>::deserialize(source)?;
    if !(1..=30).contains(&written.len()) {
        return Err(D::Error::custom("a pipeline takes 1 to 30 stages"));
    }
    let stages: Result<_, _> = written.iter().map(Stage::read).collect();
    stages.map_err(D::Error::custom)
}

fn per_class<'de, T, D>(source: D) -> Result<BTreeMap<String, T>, D::Error>
where
    T: DeserializeOwned,
    D: Deserializer<'de>,
{
    let mut written = Value::deserialize(source)?;
    if !written.is_object() {
        written = json!({ DEFAULT_CLASS: written });
    }
    serde_json::from_value(written).map_err(D::Error::custom)
}

fn malformed(at: String, error: serde_json::Error) -> Problem {
    let (code, detail) = ("malformed", error.to_string());
    Problem { at, code, detail }
}

pub(super) fn option(key: &str, label: impl Into<String>, detail: impl Into<String>) -> AskOption {
    AskOption {
        label: label.into(),
        key: Some(key.to_owned()),
        detail: detail.into(),
        recommendation_percent: None,
        recommended: false,
    }
}

pub(super) fn stop() -> AskOption {
    let detail = "이 일감을 실패로 끝내고, 이 일감을 기다리는 일감도 시작하지 않아요. \
        나중에 다시 열 수 있어요.";
    option("stop", "중단", detail)
}

pub(super) fn refused(question: &str, options: &[AskOption]) -> Option<&'static str> {
    if question.trim().is_empty() {
        return Some("question_missing");
    }
    let long = !decision_options::fits([question, "", "", ""], options);
    let refused = decision_options::stored_options(options, false).err();
    refused.or(long.then_some("decision_too_long"))
}

pub(super) fn elements(value: &Value) -> Option<Vec<(String, &Value)>> {
    let part = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    let valid = |key: &str| (1..=40).contains(&key.len()) && key.bytes().all(part);
    let mut seen = BTreeSet::new();
    let listed = value.as_array().filter(|list| list.len() <= MAX_ELEMENTS)?;
    let keyed = listed.iter().map(|element| {
        let key = element["key"].as_str().filter(|key| valid(key))?;
        seen.insert(key).then(|| (key.to_owned(), element))
    });
    keyed.collect()
}

fn stage_levels<'de, D: Deserializer<'de>>(input: D) -> Result<Option<BTreeSet<String>>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Levels {
        One(String),
        Many(BTreeSet<String>),
    }
    match Option::<Levels>::deserialize(input)? {
        None => Ok(None),
        Some(Levels::One(level)) => Ok(Some(BTreeSet::from([level]))),
        Some(Levels::Many(levels)) if levels.is_empty() => {
            Err(D::Error::custom("empty stage level list"))
        }
        Some(Levels::Many(levels)) => Ok(Some(levels)),
    }
}

impl Candidate {
    pub fn subject(&self) -> (&str, &str) {
        (self.agent.as_deref().unwrap_or_default(), &self.provider)
    }
}

impl TryFrom<Map<String, Value>> for Part {
    type Error = serde_json::Error;

    fn try_from(written: Map<String, Value>) -> Result<Self, Self::Error> {
        if written.contains_key("judges") {
            Judge::deserialize(Value::Object(written)).map(Self::Judge)
        } else {
            Maker::deserialize(Value::Object(written)).map(Self::Maker)
        }
    }
}

impl Default for OnLimit {
    fn default() -> Self {
        Self::Choices(RETRY_OR_STOP.to_vec())
    }
}

impl OnLimit {
    pub(super) fn choices(&self) -> &[LimitChoice] {
        match self {
            Self::Best => &RETRY_OR_STOP,
            Self::Choices(choices) => choices,
        }
    }
}

impl Question {
    pub(super) fn options<'a>(&self, drafts: impl Iterator<Item = &'a String>) -> Vec<AskOption> {
        let picks = drafts.map(|name| {
            let detail = "이 시안을 골라 다음 단계로 넘겨요.";
            option(&format!("pick-{name}"), format!("시안 {name}"), detail)
        });
        let written = self.options.iter().map(|by| {
            let detail = match by.result {
                ChoiceResult::Pass => "이 단계를 통과시키고 다음 단계로 넘어가요.",
                ChoiceResult::Fail => "이 단계를 떨어뜨리고 정해진 단계로 되돌려요.",
            };
            option(&by.key, &by.label, by.detail.as_deref().unwrap_or(detail))
        });
        picks.chain(written).collect()
    }
}

impl Stage {
    fn read(written: &Value) -> Result<Self, serde_json::Error> {
        let mut stage = Self::deserialize(written)?;
        let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
        let named = (1..=64).contains(&stage.id.len()) && stage.id.bytes().all(word);
        let limited = stage.limit.values().all(|limit| (1..=10).contains(limit));
        let agent = stage.role().is_some();
        let tool = stage.tool().is_some();
        let fits = match &stage.part {
            Part::Maker(maker) => (agent || tool) && !maker.outputs.is_empty(),
            Part::Judge(judge) => {
                agent == judge.criteria.is_some()
                    && (agent || judge.skip_if.is_none())
                    && (tool || judge.pass.is_empty())
            }
        };
        let choices = stage.maker().is_none_or(|maker| {
            let listed = maker.on_limit.choices();
            let times = |choice| listed.iter().filter(|by| **by == choice).count();
            let ends = [LimitChoice::Retry, LimitChoice::Stop].map(times);
            ends == [1, 1] && times(LimitChoice::Accept) <= 1
        });
        let rules = [
            (named, "id takes 1 to 64 letters, digits, _ and -"),
            (limited, "limit takes 1 to 10"),
            (agent || stage.resource.is_none(), "resource needs an agent"),
            (choices, "on_limit is best, or retry, stop and maybe accept"),
            (stage.needs.len() <= 10, "needs takes up to 10 stages"),
            ((1..=3).contains(&stage.drafts()), "candidates takes 1 to 3"),
            (
                fits,
                "outputs need an agent or a tool, pass a tool, criteria and skip_if an agent",
            ),
        ];
        if let Some((_, rule)) = rules.iter().find(|(kept, _)| !kept) {
            return Err(Error::custom(rule));
        }
        let own = stage.judges().unwrap_or(&stage.id).to_owned();
        stage.on_fail.entry(DEFAULT_CLASS.to_owned()).or_insert(own);
        stage.limit.entry(DEFAULT_CLASS.to_owned()).or_insert(3);
        stage.digest = digest(written);
        Ok(stage)
    }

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

    pub(super) fn maker(&self) -> Option<&Maker> {
        match &self.part {
            Part::Maker(maker) => Some(maker),
            Part::Judge(_) => None,
        }
    }

    pub fn single_data_output(&self) -> Option<&str> {
        let outputs = &self.maker()?.outputs;
        let (name, kind) = outputs.first_key_value()?;
        (self.drafts() == 1 && outputs.len() == 1 && *kind == OutputKind::Data).then_some(name)
    }

    pub fn commits(&self) -> bool {
        let mut kinds = self.maker().into_iter().flat_map(|by| by.outputs.values());
        kinds.any(|kind| *kind == OutputKind::Commit)
    }

    pub fn implements(&self) -> bool {
        let designs = self.id == "design" || matches!(self.role(), Some("design" | "designer"));
        matches!(self.run, Work::Agent { .. }) && !designs && self.commits()
    }

    pub(super) fn takes_best(&self) -> bool {
        let maker = self.maker();
        maker.is_some_and(|maker| matches!(maker.on_limit, OnLimit::Best))
    }

    pub fn optional(&self) -> bool {
        self.maker().is_some_and(|maker| maker.optional)
    }

    pub(super) fn judge(&self) -> Option<&Judge> {
        match &self.part {
            Part::Judge(judge) => Some(judge),
            Part::Maker(_) => None,
        }
    }

    pub fn judges(&self) -> Option<&str> {
        self.judge().map(|judge| &*judge.judges)
    }

    pub fn sends_back(&self) -> Option<&str> {
        self.on_fail.get(DEFAULT_CLASS).map(String::as_str)
    }

    pub fn gate(&self, role: &str, by: &Candidate) -> Option<String> {
        let who = json!([by.agent, by.provider]);
        match &self.run {
            Work::Agent { agent, brief } if agent == role => {
                let judge = self.judge();
                judge.map(|judge| digest(&(brief, &judge.criteria, who)))
            }
            _ => Some(digest(&(role, who))),
        }
    }

    pub(super) fn blames(&self) -> BTreeSet<&str> {
        let targets = self.on_fail.values().map(String::as_str);
        let judges = self.judges();
        targets.chain(judges).filter(|_| judges.is_some()).collect()
    }

    pub(super) fn drafts(&self) -> usize {
        self.maker().and_then(|maker| maker.candidates).unwrap_or(1)
    }

    pub(super) fn limit(&self, class: &str) -> usize {
        *self.limit.get(class).unwrap_or(&self.limit[DEFAULT_CLASS])
    }

    fn start(&self) -> String {
        let made = self.maker().map_or("", |_| "!");
        format!("{}{made}", self.id)
    }
}

impl Definition {
    pub fn comparisons() -> Value {
        let options = [
            (Op::Equal, "같음", "기준값과 같으면 통과해요."),
            (Op::AtMost, "이하", "기준값과 같거나 작으면 통과해요."),
            (Op::AtLeast, "이상", "기준값과 같거나 크면 통과해요."),
        ];
        Value::Array(options.map(|(value, label, description)| {
            json!({ "value": value, "label": label, "description": description })
        }).into())
    }

    pub fn parse(source: &Value) -> Result<Self, Vec<Problem>> {
        let whole = match Self::deserialize(source) {
            Ok(mut definition) => {
                definition.order = definition.ordered();
                return Ok(definition);
            }
            Err(error) => malformed(String::new(), error),
        };
        let mut problems = Vec::new();
        for stage in source["stages"].as_array().into_iter().flatten() {
            let at = format!("stages.{}", stage["id"].as_str().unwrap_or("?"));
            if let Err(error) = Stage::read(stage) {
                let images_error = stage
                    .pointer("/run/decision/images")
                    .and_then(|images| Vec::<String>::deserialize(images).err());
                problems.push(match images_error {
                    Some(error) => malformed(format!("{at}.run.decision.images"), error),
                    None => malformed(at, error),
                });
            }
        }
        for (role, listed) in source["roles"].as_object().into_iter().flatten() {
            for (index, by) in listed.as_array().into_iter().flatten().enumerate() {
                let at = format!("roles.{role}[{index}]");
                let error = Candidate::deserialize(by).err();
                problems.extend(error.map(|error| malformed(at, error)));
            }
        }
        if problems.is_empty() {
            problems.push(whole);
        }
        Err(problems)
    }

    pub fn stage(&self, id: &str) -> Option<&Stage> {
        self.stages.iter().find(|stage| stage.id == id)
    }

    pub(super) fn made_by<'a>(&'a self, stage: &'a Stage) -> Option<&'a Stage> {
        stage.judges().map_or(Some(stage), |id| self.stage(id))
    }

    pub fn code_stage(&self, stage: &Stage) -> bool {
        self.made_by(stage)
            .is_some_and(|made| made.role().is_some() && made.commits())
    }

    pub fn takes_model(&self, role: &str) -> bool {
        let mut stages = self.stages.iter();
        stages.any(|stage| stage.role() == Some(role) && self.code_stage(stage))
    }

    pub fn judges_commit(&self, stage: &Stage, role: &str) -> bool {
        let target = stage.judges().and_then(|id| self.stage(id));
        role != "triage" && target.is_some_and(Stage::commits)
    }

    pub fn by_draft(&self, stage: &Stage) -> bool {
        self.made_by(stage).is_some_and(|maker| maker.drafts() > 1)
    }

    pub(super) fn each<'a>(&'a self, stage: &'a Stage) -> Option<(&'a str, &'a str)> {
        let maker = self.made_by(stage)?.maker()?;
        maker.each.as_deref()?.split_once('.')
    }

    pub(super) fn judges_of<'a>(&'a self, maker: &'a Stage) -> impl Iterator<Item = &'a Stage> {
        let judges = |stage: &&Stage| stage.judges() == Some(&*maker.id);
        self.stages.iter().filter(judges)
    }

    pub(super) fn picker<'a>(&'a self, maker: &'a Stage) -> Option<&'a Stage> {
        let mut judges = self.judges_of(maker).filter(|_| maker.drafts() > 1);
        judges.find(|judge| judge.tool().is_none())
    }

    pub(super) fn needs<'a>(&'a self, stage: &'a Stage) -> BTreeSet<&'a str> {
        let mut needs: BTreeSet<&str> = stage.needs.iter().map(String::as_str).collect();
        let judged = stage.judges().and_then(|id| self.stage(id));
        if let Some(maker) = judged.filter(|maker| maker.drafts() > 1) {
            let tools = self.judges_of(maker).filter(|by| by.tool().is_some());
            let ahead = tools.take_while(|by| by.id != stage.id);
            needs.extend(ahead.map(|by| &*by.id));
        }
        needs
    }

    pub(super) fn early<'a>(&'a self, stage: &'a Stage) -> impl Iterator<Item = &'a Stage> {
        let needs = self.needs(stage).into_iter();
        let judges = needs.filter_map(|id| self.stage(id));
        judges.filter(|by| by.judges().is_some() && by.judges() != stage.judges())
    }

    pub(super) fn listed(&self, stage: &Stage, target: &str) -> bool {
        let each = self.stage(target).and_then(|target| self.each(target));
        each.is_some() && each != self.each(stage)
    }

    pub(super) fn pool(&self, role: &str, level: Option<&str>) -> Vec<&Candidate> {
        let role = self.roles.get(role).map_or(&[][..], |role| role);
        let threads = role.iter().filter(|by| by.lane.is_none());
        let at = |level| {
            let threads = threads.clone();
            threads.filter(move |by| by.level.as_deref() == level)
        };
        let pool: Vec<_> = at(level).collect();
        if pool.is_empty() {
            at(None).collect()
        } else {
            pool
        }
    }

    fn nodes(&self) -> Vec<(String, Vec<String>)> {
        let mut nodes = Vec::new();
        for stage in &self.stages {
            let needs = self.needs(stage).into_iter();
            let source = self.each(stage).map(|(source, _)| source);
            let judged = stage.judges().map(|judged| format!("{judged}!"));
            let mut before: BTreeSet<_> = needs.chain(source).map(str::to_owned).collect();
            before.extend(judged);
            let before = before.into_iter().collect();
            if stage.maker().is_none() {
                nodes.push((stage.id.clone(), before));
                continue;
            }
            let made = format!("{}!", stage.id);
            let early = self.early(stage).filter_map(|judge| self.made_by(judge));
            let others = self.judges_of(stage).chain(early);
            let mut passed: BTreeSet<_> = others.map(|other| other.id.clone()).collect();
            passed.insert(made.clone());
            nodes.push((made, before));
            nodes.push((stage.id.clone(), passed.into_iter().collect()));
        }
        nodes
    }

    fn ordered(&mut self) -> Vec<usize> {
        let nodes = self.nodes();
        let names = self.stages.iter().map(|s| (s.start(), s.id.clone()));
        let starts: Vec<_> = names.collect();
        let mut after: HashMap<&str, Vec<&str>> = HashMap::new();
        for (id, needs) in &nodes {
            for need in needs {
                after.entry(need).or_default().push(id);
            }
        }
        for stage in self.stages.iter_mut().filter(|s| s.level.is_some()) {
            let start = stage.start();
            let later = dag::reachable(&start, &after);
            let next = starts
                .iter()
                .filter(|(node, _)| later.contains(node.as_str()));
            stage.successors = next.map(|(_, id)| id.clone()).collect();
        }
        let mut order: Vec<&str> = Vec::new();
        loop {
            let listed = nodes.iter().map(|(id, needs)| (&**id, &**needs));
            let next = dag::ready(listed, |id| order.contains(&id), |_| false).ready;
            if next.is_empty() {
                break;
            }
            order.extend(next);
        }
        let place = |node: &str| starts.iter().position(|(start, _)| start == node);
        order.into_iter().filter_map(place).collect()
    }

    pub fn check(&self, catalog: &Catalog) -> Vec<Problem> {
        let mut check = Check {
            definition: self,
            catalog,
            at: String::new(),
            problems: Vec::new(),
        };
        check.whole();
        for stage in &self.stages {
            check.at = format!("stages.{}", stage.id);
            check.stage(stage);
        }
        for (role, listed) in &self.roles {
            for (index, by) in listed.iter().enumerate() {
                check.at = format!("roles.{role}[{index}]");
                check.candidate(role, by);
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
    at: String,
    problems: Vec<Problem>,
}

impl Check<'_> {
    fn flag(&mut self, broken: bool, field: &str, code: &'static str, detail: &str) {
        if broken {
            let (at, detail) = (format!("{}{field}", self.at), detail.to_owned());
            self.problems.push(Problem { at, code, detail });
        }
    }

    fn whole(&mut self) {
        let definition = self.definition;
        if let Some(last) = &definition.release_after {
            let missing = definition.stage(last).is_none();
            self.flag(missing, "release_after", UNKNOWN, last);
        }
        let tools = definition.stages.iter().filter_map(Stage::tool);
        let mut tools = tools.filter_map(|call| self.catalog.tools.get(&call.tool));
        let paid = tools.any(|tool| tool.paid.is_some());
        let funded = definition.budget_usd.map_or(!paid, |usd| usd > 0.0);
        self.flag(!funded, "budget_usd", "budget_missing", "above 0");
    }

    fn candidate(&mut self, role: &str, by: &Candidate) {
        let provider = &by.provider;
        let Some(agent) = by.agent.as_ref().filter(|_| by.lane.is_none()) else {
            return self.flag(true, "", "malformed", "an agent");
        };
        let sized = by.model.is_some() || by.effort.is_some();
        let unsupported = sized && !self.definition.takes_model(role);
        self.flag(unsupported, "", "model_needs_code_stage", agent);
        for s in by.model.iter().chain(&by.effort) {
            let bad = s.is_empty() || s.starts_with('-') || s.contains(char::is_whitespace);
            self.flag(bad, "", "malformed", agent);
        }
        let thread = (agent.clone(), provider.clone());
        let missing = !self.catalog.threads.contains(&thread);
        self.flag(missing, "", UNKNOWN, &format!("{agent}/{provider}"));
    }

    fn stage(&mut self, stage: &Stage) {
        let definition = self.definition;
        let same = |other: &&Stage| other.id == stage.id;
        let repeated = definition.stages.iter().filter(same).count() > 1;
        self.flag(repeated, "", "duplicate_name", &stage.id);
        for need in &stage.needs {
            self.flag(definition.stage(need).is_none(), ".needs", UNKNOWN, need);
        }
        let inputs = stage.needs.iter().map(|id| (".needs", id.as_str()));
        let judged = stage.judges().map(|id| (".judges", id));
        let each = definition.each(stage).map(|(id, _)| (".each", id));
        for (field, id) in inputs.chain(judged).chain(each) {
            let required = definition.stage(id).filter(|by| !by.optional());
            let missing = required.is_some_and(|by| by.level.is_some() && by.level != stage.level);
            self.flag(missing, field, NOT_HERE, id);
        }
        let near = stage.needs.iter().filter_map(|need| definition.stage(need));
        let lists = near.chain([stage]).filter_map(|near| definition.each(near));
        let mixed = lists.collect::<BTreeSet<_>>().len() > 1;
        self.flag(mixed, ".needs", NOT_HERE, "one each per join");
        match &stage.run {
            Work::Agent { agent, .. } => {
                let empty = definition.roles.get(agent).is_none_or(Vec::is_empty);
                self.flag(empty, ".run.agent", UNKNOWN, agent);
                if let Some(name) = &stage.resource {
                    self.flag(
                        !self.catalog.resources.contains_key(name),
                        ".resource",
                        UNKNOWN,
                        name,
                    );
                }
            }
            Work::Tool(call) => self.call(stage, call),
            Work::Decision { decision } => self.decision(stage, decision),
        }
        match &stage.part {
            Part::Maker(maker) => self.maker(stage, maker),
            Part::Judge(judge) => self.judge(judge),
        }
    }

    fn call(&mut self, stage: &Stage, call: &ToolCall) {
        let Some(tool) = self.catalog.tools.get(&call.tool) else {
            return self.flag(true, ".run.tool", UNKNOWN, &call.tool);
        };
        let per = tool.paid.as_ref().is_some_and(|price| price.per.is_some());
        let alone = per && self.definition.each(stage).is_none();
        self.flag(alone, ".run.tool", NOT_HERE, "a per price needs each");
        for gate in stage.judge().into_iter().flat_map(|judge| &judge.pass) {
            let unknown = !tool.measures.contains(&gate.measure);
            self.flag(unknown, ".pass", UNKNOWN, &gate.measure);
        }
        for class in stage.on_fail.keys().filter(|class| *class != DEFAULT_CLASS) {
            let unknown = !tool.fail_classes.contains(class);
            self.flag(unknown, ".on_fail", UNKNOWN, class);
        }
        let batched = tool.batch_max.is_some_and(|most| most > 1);
        let early = batched && self.definition.early(stage).next().is_some();
        self.flag(early, ".needs", NOT_HERE, "a batch waits for whole stages");
        self.params(".run.with", call, tool);
    }

    fn params(&mut self, at: &str, call: &ToolCall, tool: &Tool) {
        for (name, value) in &call.with {
            match tool.params.get(name) {
                None => self.flag(true, at, UNKNOWN, name),
                Some(choices) if !choices.is_empty() && !choices.contains(value) => {
                    self.flag(true, at, NOT_HERE, name)
                }
                _ => (),
            }
        }
    }

    fn maker(&mut self, stage: &Stage, maker: &Maker) {
        let definition = self.definition;
        let listed = |each: &String| {
            let (source, output) = each.split_once('.')?;
            let source = definition.stage(source)?.maker()?;
            let plain = source.each.is_none() && !source.optional;
            Some(plain && *source.outputs.get(output)? == OutputKind::Data)
        };
        let each = maker.each.as_ref();
        let broken = each.is_some_and(|each| listed(each) != Some(true));
        self.flag(broken, ".each", NOT_HERE, "a data list of a required stage");
        let mut picks = definition.judges_of(stage).filter(|by| by.tool().is_none());
        let picker = picks
            .next()
            .filter(|by| by.level.is_none() || by.level == stage.level);
        let picked = picker.is_some() && picks.next().is_none();
        let file = maker.outputs.values().eq([&OutputKind::File]);
        let broken = stage.drafts() > 1 && !(file && picked);
        let rule = "2 or 3 need one file output and one agent or decision judge";
        self.flag(broken, ".candidates", NOT_HERE, rule);
    }

    fn judge(&mut self, judge: &Judge) {
        let judged = self.definition.stage(&judge.judges);
        self.flag(judged.is_none(), ".judges", UNKNOWN, &judge.judges);
        let nested = judged.is_some_and(|judged| judged.maker().is_none());
        self.flag(nested, ".judges", NOT_HERE, "a judge has no outputs");
        if let Some(Criteria::Listed(listed)) = &judge.criteria {
            let ids: BTreeSet<_> = listed.iter().map(|criterion| &criterion.id).collect();
            let repeated = listed.is_empty() || ids.len() < listed.len();
            self.flag(repeated, ".criteria", "malformed", "1 or more distinct ids");
        }
        if let Some(call) = &judge.skip_if {
            let tool = self.catalog.tools.get(&call.tool);
            let skips = tool.is_some_and(|tool| tool.measures.iter().any(|m| m == "skip"));
            self.flag(!skips, ".skip_if", UNKNOWN, &call.tool);
            let paid = tool.is_some_and(|tool| tool.paid.is_some());
            self.flag(paid, ".skip_if", NOT_HERE, "a paid tool needs a stage");
            let picks = judged.is_some_and(|judged| judged.drafts() > 1);
            self.flag(picks, ".skip_if", NOT_HERE, "a picking judge always runs");
            if let Some(tool) = tool {
                self.params(".skip_if.with", call, tool);
            }
        }
    }

    fn decision(&mut self, stage: &Stage, question: &Question) {
        let definition = self.definition;
        let mut targets = stage.on_fail.values();
        let keyed = targets.any(|target| definition.listed(stage, target));
        self.flag(keyed, ".on_fail", NOT_HERE, "a decision names no elements");
        let drafts = definition.made_by(stage).map_or(1, Stage::drafts);
        let mut written = question.options.iter();
        let passes = written.any(|option| option.result == ChoiceResult::Pass);
        let misplaced = passes == (drafts > 1);
        let rule = "pass is for a single draft";
        self.flag(misplaced, ".run.decision", NOT_HERE, rule);
        let mut counts = if drafts > 1 { 1..=drafts } else { 0..=0 };
        let refused = counts.find_map(|count| {
            let names = (0..count).map(|index| format!("{index:07}a"));
            let names: Vec<_> = names.collect();
            refused(&question.ask, &question.options(names.iter()))
        });
        if let Some(code) = refused {
            self.flag(true, ".run.decision", code, &question.ask);
        }
        if let Some(images) = &question.images {
            let field = ".run.decision.images";
            let limited = (1..=4).contains(&images.len());
            if !limited || images.iter().collect::<BTreeSet<_>>().len() != images.len() {
                return self.flag(true, field, "malformed", "1 to 4 distinct names");
            }
            if let Some(maker) = definition.made_by(stage).and_then(Stage::maker) {
                for name in images {
                    match maker.outputs.get(name) {
                        None => self.flag(true, field, UNKNOWN, name),
                        Some(kind) if *kind != OutputKind::File => {
                            self.flag(true, field, NOT_HERE, name)
                        }
                        Some(_) => {
                            let bad = name.trim().is_empty()
                                || name.contains('\0')
                                || name.encode_utf16().count() > 1024;
                            self.flag(bad, field, "malformed", "invalid image caption");
                        }
                    }
                }
            }
        }
    }

    fn cycle(&mut self, path: &[String]) {
        let definition = self.definition;
        self.at = format!("stages.{}", path[0].trim_end_matches('!'));
        let mut stages = Vec::new();
        for node in &path[..path.len() - 1] {
            let id = node.trim_end_matches('!');
            match stages.iter().position(|&stage| stage == id) {
                None => stages.push(id),
                Some(index) if node.ends_with('!') => stages.truncate(index + 1),
                Some(index) => {
                    stages.drain(..index);
                    break;
                }
            }
        }
        if stages.len() > 1 {
            stages.push(stages[0]);
        }
        let names: Vec<_> = stages
            .into_iter()
            .map(|id| definition.stage(id).map_or(id, |stage| stage.name.as_str()))
            .collect();
        self.flag(true, "", "cycle", &names.join(" → "));
    }

    fn graph(&mut self) {
        let definition = self.definition;
        let nodes = definition.nodes();
        let names = nodes.iter().map(|(id, _)| &**id);
        let ids = names.enumerate().map(|(index, id)| (id, index)).collect();
        let listed = nodes.iter().map(|(id, needs)| (&**id, &**needs));
        if let Err(DagError::Cycle(path)) = dag::validate_dependencies(&ids, listed) {
            return self.cycle(&path);
        }
        let mut edges: HashMap<&str, Vec<&str>> = HashMap::new();
        for (id, needs) in &nodes {
            edges.insert(id, needs.iter().map(String::as_str).collect());
        }
        for stage in &definition.stages {
            self.at = format!("stages.{}", stage.id);
            let start = stage.start();
            let before = dag::reachable(&start, &edges);
            for target in stage.on_fail.values().filter(|target| **target != stage.id) {
                let ahead = !before.contains(&*format!("{target}!"));
                self.flag(ahead, ".on_fail", NOT_HERE, "itself or an earlier stage");
            }
            self.subjects(stage);
        }
    }

    fn subjects(&mut self, stage: &Stage) {
        let definition = self.definition;
        let blamed = stage.blames();
        let Some(role) = stage.role().filter(|_| !blamed.is_empty()) else {
            return;
        };
        let candidates = definition.roles.values().flatten();
        let levels: BTreeSet<_> = match &stage.level {
            Some(only) => only.iter().map(|s| Some(s.as_str())).collect(),
            None => candidates
                .map(|by| by.level.as_deref())
                .chain([None])
                .collect(),
        };
        for level in levels {
            let pool = |role| definition.pool(role, level).into_iter();
            let subjects = |role| pool(role).map(Candidate::subject);
            let mut judges: BTreeSet<_> = subjects(role).collect();
            let mut makers: Vec<BTreeSet<_>> = Vec::new();
            for maker in blamed.iter().filter_map(|id| definition.stage(id)) {
                let role = maker.role().filter(|_| maker.maker().is_some());
                let made = role.into_iter().flat_map(subjects).collect();
                if definition.listed(stage, &maker.id) {
                    judges = &judges - &made;
                } else {
                    makers.push(made);
                }
            }
            let level = level.unwrap_or("no level");
            let every = makers.iter().flatten().copied().collect();
            let able = makers.iter().filter(|made| !made.is_disjoint(&judges));
            let covered = judges.is_subset(&every) && judges.len() <= able.count();
            self.flag(covered, ".run.agent", "judge_without_other_subject", level);
        }
    }
}

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Display;

use serde::de::{DeserializeOwned, Deserializer, Error};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::domain::decision_options::{self, AskOption};
use crate::utils::dag::{self, DagError};

pub const BUDGET_STAGE: &str = "$budget";
pub(super) const DEFAULT_CLASS: &str = "default";
const MAX_ELEMENTS: usize = 100;
pub const ITEMS: &str = "items";
const UNKNOWN: &str = "unknown_name";
const NOT_HERE: &str = "not_allowed_here";
pub(super) static RETRY_OR_STOP: [LimitChoice; 2] = [LimitChoice::Retry, LimitChoice::Stop];

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ScreenCheckConfig {
    pub review: String,
    pub check: String,
    pub confirm: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    pub pipeline: String,
    pub release_after: Option<String>,
    pub budget_usd: Option<f64>,
    pub screen_check: Option<ScreenCheckConfig>,
    #[serde(default)]
    pub roles: BTreeMap<String, Vec<Candidate>>,
    #[serde(deserialize_with = "stages")]
    pub stages: Vec<Stage>,
    #[serde(skip)]
    pub(super) order: Vec<usize>,
    #[serde(skip)]
    pub(super) before_split: BTreeSet<String>,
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
    expecting = "run에는 {agent, brief, candidates?}, {tool, with}, {decision: {ask, options, images?}} 가운데 하나만 적어 주세요."
)]
pub enum Work {
    Agent {
        agent: String,
        brief: String,
        #[serde(default, deserialize_with = "listed")]
        candidates: Option<Vec<Candidate>>,
    },
    Tool(ToolCall),
    Decision {
        decision: Question,
    },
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
    #[serde(default, deserialize_with = "listed")]
    pub images: Option<Vec<String>>,
}

fn listed<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    source: D,
) -> Result<Option<Vec<T>>, D::Error> {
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
#[serde(
    rename_all = "snake_case",
    expecting = "criteria에는 acceptance를 적거나 id와 text가 있는 합격 기준 목록을 적어 주세요."
)]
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
#[serde(
    rename_all = "snake_case",
    expecting = "on_limit에는 best를 적거나, retry와 stop을 하나씩 넣고 accept는 많아야 하나만 넣어 주세요."
)]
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
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub worktree_dirs: BTreeMap<String, String>,
    #[serde(default)]
    pub tools: BTreeMap<String, Tool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub clouds: BTreeMap<String, CloudConfig>,
    #[serde(default)]
    pub pause_safe_tools: BTreeSet<String>,
    pub landing_rules: Option<LandingRules>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ops_alerts: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CloudConfig {
    pub provider: String,
    pub tool: String,
    pub seats: u32,
    pub repos: BTreeSet<String>,
    pub stages: BTreeSet<String>,
}

impl CloudConfig {
    pub fn allows_repo(&self, repo: &str) -> bool {
        self.repos
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(repo))
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LandingRules {
    pub tools: BTreeSet<String>,
    pub verifier: String,
    pub input: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub screen_check: bool,
}

impl WorkspaceConfig {
    pub fn cloud_tool(&self, name: &str) -> bool {
        let program = |name: &str| self.tools.get(name).and_then(|tool| tool.argv.first());
        self.clouds.values().any(|cloud| {
            cloud.tool == name
                || program(name).is_some_and(|p| {
                    program(&cloud.tool)
                        .is_some_and(|q| std::path::Path::new(p) == std::path::Path::new(q))
                })
        })
    }

    pub fn regular_tool(&self, name: &str) -> Option<&Tool> {
        self.tools.get(name).filter(|_| !self.cloud_tool(name))
    }

    pub fn regular_tools(&self) -> BTreeMap<String, Tool> {
        self.tools
            .iter()
            .filter(|(name, _)| !self.cloud_tool(name))
            .map(|(name, tool)| (name.clone(), tool.clone()))
            .collect()
    }

    pub fn cloud_tool_hash(&self, name: &str) -> Option<String> {
        let cloud = self.clouds.get(name)?;
        Some(digest(&(
            &self.tools_dir,
            &cloud.provider,
            self.tools.get(&cloud.tool)?,
        )))
    }

    pub fn tool_hash(&self, name: &str) -> Option<String> {
        let mut tool = serde_json::to_value(self.regular_tool(name)?).ok()?;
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
    pub threads: &'a BTreeMap<(String, String), Result<(), String>>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Problem {
    pub at: String,
    pub code: &'static str,
    pub detail: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "PipelineUse"))]
pub struct Use {
    #[serde(skip_serializing_if = "String::is_empty")]
    #[cfg_attr(feature = "dashboard-ts", ts(as = "Option<String>", optional))]
    pub project: String,
    pub revision: i64,
    pub name: String,
    pub stages: Vec<String>,
    #[serde(default)]
    pub bind: BTreeMap<String, String>,
}

pub fn stage_of<'a>(definition: &'a Value, id: &str) -> Option<&'a Value> {
    let mut stages = definition["stages"].as_array()?.iter();
    stages.find(|stage| stage["id"] == id)
}

impl Use {
    pub fn read(at: &str, stage: &Value) -> Result<Option<Self>, Problem> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Entry {
            #[serde(rename = "use")]
            shared: Use,
        }
        if stage.get("use").is_none() {
            return Ok(None);
        }
        let shared = Entry::deserialize(stage).map(|entry| entry.shared);
        let shared = shared.map_err(|error| malformed(at.to_owned(), error))?;
        let distinct: BTreeSet<_> = shared.stages.iter().collect();
        if shared.name.trim().is_empty()
            || shared.stages.is_empty()
            || distinct.len() < shared.stages.len()
        {
            let rule = "묶음에는 이름(name)과 가져올 단계(stages)를 겹치지 않게 적어 주세요.";
            return Err(malformed(at.to_owned(), Error::custom(rule)));
        }
        Ok(Some(shared))
    }

    fn bound<'a>(&'a self, id: &'a str) -> &'a str {
        self.bind.get(id).map_or(id, String::as_str)
    }

    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.stages.iter().map(|id| self.bound(id))
    }

    pub fn expand(&self, source: &Value) -> Result<Vec<Value>, Problem> {
        let mut unused: BTreeSet<&str> = self.bind.keys().map(String::as_str).collect();
        let mut stages = Vec::new();
        for id in &self.stages {
            let mut stage = stage_of(source, id).cloned().ok_or_else(|| {
                let detail = format!("원본에 {id} 단계가 없으니 있는 단계로 바꿔 주세요.");
                unknown(format!("stages.{id}"), detail)
            })?;
            self.rename(id, &mut stage, &mut unused)?;
            stages.push(stage);
        }
        if let Some(id) = unused.first() {
            let detail = format!("묶음에서 쓰지 않는 {id} 이름이 bind에 있으니 빼 주세요.");
            return Err(unknown(format!("bind.{id}"), detail));
        }
        Ok(stages)
    }

    fn rename(
        &self,
        stage_id: &str,
        stage: &mut Value,
        unused: &mut BTreeSet<&str>,
    ) -> Result<(), Problem> {
        let mut rename = |field: &str, id: &str| {
            unused.remove(id);
            if self.bind.contains_key(id) || self.stages.iter().any(|own| own == id) {
                return Ok(self.bound(id).to_owned());
            }
            let detail = format!(
                "가져오지 않는 {id} 단계를 가리키니 bind에 이 프로젝트의 단계를 적어 주세요."
            );
            Err(unknown(format!("stages.{stage_id}.{field}"), detail))
        };
        for field in ["id", "judges", "needs", "on_fail"] {
            let places: Vec<&mut Value> = match stage.get_mut(field) {
                Some(Value::Array(ids)) => ids.iter_mut().collect(),
                Some(Value::Object(targets)) => targets.values_mut().collect(),
                Some(id) => vec![id],
                None => Vec::new(),
            };
            for place in places {
                if let Value::String(id) = place {
                    *id = rename(field, id)?;
                }
            }
        }
        if let Some(Value::String(each)) = stage.get_mut("each")
            && let Some((from, output)) = each.split_once('.')
        {
            *each = format!("{}.{output}", rename("each", from)?);
        }
        Ok(())
    }
}

fn unknown(at: String, detail: String) -> Problem {
    let code = UNKNOWN;
    Problem { at, code, detail }
}

pub fn digest(value: &impl Serialize) -> String {
    hex::encode(Sha256::digest(json!(value).to_string()))
}

fn stages<'de, D: Deserializer<'de>>(source: D) -> Result<Vec<Stage>, D::Error> {
    let written = Vec::<Value>::deserialize(source)?;
    if !(1..=30).contains(&written.len()) {
        return Err(D::Error::custom("단계는 1개에서 30개까지 넣어 주세요."));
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

fn misplaced_candidates(at: &str, stage: &Value) -> Vec<Problem> {
    let refused = |at: String, detail: &str| {
        let (code, detail) = ("malformed", detail.to_owned());
        vec![Problem { at, code, detail }]
    };
    if stage["candidates"].is_array() {
        return refused(
            format!("{at}.candidates"),
            "단계의 candidates에는 시안 수를 적어요. 담당 후보 목록은 run 안의 \
            candidates에 적어 주세요.",
        );
    }
    let Some(listed) = stage.pointer("/run/candidates") else {
        return Vec::new();
    };
    let at = format!("{at}.run.candidates");
    if listed.is_array() {
        return unreadable_candidates(&at, listed);
    }
    refused(
        at,
        "run의 candidates에는 담당 후보 목록을 적어 주세요. 시안 수는 단계의 \
        candidates에 적어 주세요.",
    )
}

fn unreadable_candidates(at: &str, listed: &Value) -> Vec<Problem> {
    let listed = listed.as_array().into_iter().flatten().enumerate();
    let problems = listed.filter_map(|(index, by)| {
        let error = Candidate::deserialize(by).err()?;
        Some(malformed(format!("{at}[{index}]"), error))
    });
    problems.collect()
}

fn malformed(at: String, error: serde_json::Error) -> Problem {
    let (code, detail) = ("malformed", unreadable(&error.to_string()));
    Problem { at, code, detail }
}

fn unreadable(error: &str) -> String {
    let mut quoted = error.split('`').skip(1).step_by(2);
    let name = quoted.next().unwrap_or_default();
    let known = quoted.collect::<Vec<_>>().join(", ");
    if error.starts_with("missing field") {
        format!("{name} 칸이 빠졌으니 채워 주세요.")
    } else if error.starts_with("unknown field") {
        format!("{name} 칸은 쓸 수 없으니 빼 주세요. 쓸 수 있는 칸: {known}")
    } else if error.starts_with("unknown variant") {
        format!("{name} 값은 쓸 수 없으니 바꿔 주세요. 쓸 수 있는 값: {known}")
    } else if error.starts_with("invalid ") {
        let (found, wanted) = error.split_once(", expected ").unwrap_or((error, ""));
        let found = found.split_once(": ").map_or(found, |(_, found)| found);
        let found = found.find(['`', '"']).map_or(found, |at| &found[at..]);
        let found = match found.trim_matches(['`', '"']) {
            "sequence" => "목록",
            "map" => "묶음",
            found => found,
        };
        let wanted = match wanted {
            "a string" => "글",
            "a sequence" => "목록",
            "a boolean" => "true나 false",
            "u32" | "usize" => "0 이상의 정수",
            "f64" => "숫자",
            _ => "정해진 형식의 값",
        };
        format!("{found} 값을 적은 자리에는 {wanted}만 쓸 수 있으니 바꿔 주세요.")
    } else {
        error.to_owned()
    }
}

fn question_refusal(code: &str) -> &'static str {
    match code {
        "question_missing" => "사람에게 물을 말(ask)이 비었으니 적어 주세요.",
        "options_must_be_two_to_five" => "선택지는 시안까지 합쳐 2개에서 5개로 맞춰 주세요.",
        "option_names_must_be_distinct_words" => {
            "선택지의 이름과 key는 번호가 아닌 말로 서로 다르게 적어 주세요."
        }
        "decision_too_long" => "물을 말과 선택지가 너무 기니 줄여 주세요.",
        _ => "물을 말과 선택지를 다시 확인해 주세요.",
    }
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
    #[serde(
        untagged,
        expecting = "level에는 난이도 하나나 난이도 목록을 적어 주세요."
    )]
    enum Levels {
        One(String),
        Many(BTreeSet<String>),
    }
    match Option::<Levels>::deserialize(input)? {
        None => Ok(None),
        Some(Levels::One(level)) => Ok(Some(BTreeSet::from([level]))),
        Some(Levels::Many(levels)) if levels.is_empty() => Err(D::Error::custom(
            "난이도(level) 목록이 비었으니 난이도를 적거나 level을 빼 주세요.",
        )),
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
        let (fits, parts) = match &stage.part {
            Part::Maker(maker) => (
                (agent || tool) && !maker.outputs.is_empty(),
                "검사 단계가 아니면 에이전트나 도구가 맡고 \
                결과물(outputs)을 하나 이상 적어 주세요.",
            ),
            Part::Judge(judge) => (
                agent == judge.criteria.is_some()
                    && (agent || judge.skip_if.is_none())
                    && (tool || judge.pass.is_empty()),
                "검사 단계에서 criteria는 에이전트가 맡을 때 꼭 적고, \
                skip_if는 에이전트, pass는 도구가 맡을 때만 적어 주세요.",
            ),
        };
        let choices = stage.maker().is_none_or(|maker| {
            let listed = maker.on_limit.choices();
            let times = |choice| listed.iter().filter(|by| **by == choice).count();
            let ends = [LimitChoice::Retry, LimitChoice::Stop].map(times);
            ends == [1, 1] && times(LimitChoice::Accept) <= 1
        });
        let rules = [
            (
                named,
                "단계 id는 영문, 숫자, _, -만 써서 64자까지 적어 주세요.",
            ),
            (limited, "시도 횟수(limit)는 1에서 10까지 적어 주세요."),
            (
                agent || stage.resource.is_none(),
                "자원(resource)은 에이전트가 맡는 단계에만 적을 수 있으니 빼 주세요.",
            ),
            (
                choices,
                "on_limit에는 best를 적거나, retry와 stop을 하나씩 넣고 \
                accept는 많아야 하나만 넣어 주세요.",
            ),
            (
                stage.needs.len() <= 10,
                "먼저 끝나야 하는 단계(needs)는 10개까지 적어 주세요.",
            ),
            (
                (1..=3).contains(&stage.drafts()),
                "시안 수(candidates)는 1에서 3까지 적어 주세요.",
            ),
            (fits, parts),
        ];
        if let Some((_, rule)) = rules.iter().find(|(kept, _)| !kept) {
            return Err(Error::custom(rule));
        }
        let own = stage.judges().unwrap_or(&stage.id).to_owned();
        stage.on_fail.entry(DEFAULT_CLASS.to_owned()).or_insert(own);
        stage.limit.entry(DEFAULT_CLASS.to_owned()).or_insert(3);
        let mut work = written.clone();
        if let Some(run) = work["run"].as_object_mut() {
            run.remove("candidates");
        }
        stage.digest = digest(&work);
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

    pub fn candidates(&self) -> Option<&[Candidate]> {
        match &self.run {
            Work::Agent { candidates, .. } => candidates.as_deref(),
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

    pub fn splits(&self) -> bool {
        self.maker().is_some_and(|maker| {
            maker.outputs.get(ITEMS) == Some(&OutputKind::Data)
                && maker.optional
                && maker.each.is_none()
                && maker.candidates.is_none()
        })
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
            Work::Agent { agent, brief, .. } if agent == role => {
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
                let misplaced = misplaced_candidates(&at, stage);
                if !misplaced.is_empty() {
                    problems.extend(misplaced);
                    continue;
                }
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
            problems.extend(unreadable_candidates(&format!("roles.{role}"), listed));
        }
        if problems.is_empty() {
            problems.push(whole);
        }
        Err(problems)
    }

    pub fn stage(&self, id: &str) -> Option<&Stage> {
        self.stages.iter().find(|stage| stage.id == id)
    }

    pub fn splitter(&self) -> Option<&Stage> {
        self.stages.iter().find(|stage| stage.splits())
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
        stages.any(|stage| {
            stage.role() == Some(role)
                && (self.code_stage(stage) || self.judges_commit(stage, role))
        })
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

    pub fn candidates(&self) -> impl Iterator<Item = &Candidate> {
        let own = self.stages.iter().filter_map(Stage::candidates).flatten();
        self.roles.values().flatten().chain(own)
    }

    pub fn assigned<'a>(&'a self, stage: &'a Stage, role: &str) -> &'a [Candidate] {
        let own = stage.candidates().filter(|_| stage.role() == Some(role));
        own.unwrap_or_else(|| self.roles.get(role).map_or(&[], Vec::as_slice))
    }

    fn subjects<'a>(
        &'a self,
        stage: &'a Stage,
        level: Option<&str>,
    ) -> BTreeSet<(&'a str, &'a str)> {
        let pool = stage.role().map(|role| self.pool(stage, role, level));
        pool.into_iter().flatten().map(Candidate::subject).collect()
    }

    pub(super) fn pool<'a>(
        &'a self,
        stage: &'a Stage,
        role: &str,
        level: Option<&str>,
    ) -> Vec<&'a Candidate> {
        let listed = self.assigned(stage, role);
        let threads = listed.iter().filter(|by| by.lane.is_none());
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
        let split = self
            .splitter()
            .map(|stage| (stage.id.clone(), stage.start()));
        self.before_split = split.map_or_else(BTreeSet::new, |(id, start)| {
            let needs = nodes
                .iter()
                .map(|(id, needs)| (&**id, needs.iter().map(|by| &**by)));
            let needs = needs.map(|(id, needs)| (id, needs.collect())).collect();
            let ahead = dag::reachable(&start, &needs);
            let made = starts
                .iter()
                .filter(|(node, _)| ahead.contains(node.as_str()));
            made.map(|(_, id)| id.clone()).chain([id]).collect()
        });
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
        check.flag(
            !self.valid_screen_check(),
            ".screen_check",
            "screen_gate_invalid",
            "화면 확인에 필요한 필수 리뷰, 시험, 확인 단계와 연결을 지정해 주세요.",
        );
        for stage in &self.stages {
            check.at = format!("stages.{}", stage.id);
            check.stage(stage);
            let role = stage.role().unwrap_or_default();
            for (index, by) in stage.candidates().into_iter().flatten().enumerate() {
                check.at = format!("stages.{}.run.candidates[{index}]", stage.id);
                check.candidate(role, by, Some(stage));
            }
        }
        for (role, listed) in &self.roles {
            for (index, by) in listed.iter().enumerate() {
                check.at = format!("roles.{role}[{index}]");
                check.candidate(role, by, None);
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
    fn flag(&mut self, broken: bool, field: &str, code: &'static str, detail: impl Display) {
        if broken {
            let (at, detail) = (format!("{}{field}", self.at), detail.to_string());
            self.problems.push(Problem { at, code, detail });
        }
    }

    fn whole(&mut self) {
        let definition = self.definition;
        if let Some(last) = &definition.release_after {
            let missing = definition.stage(last).is_none();
            self.flag(
                missing,
                "release_after",
                UNKNOWN,
                format_args!("release_after에 적은 {last} 단계가 없으니 있는 단계로 바꿔 주세요."),
            );
        }
        let tools = definition.stages.iter().filter_map(Stage::tool);
        let mut tools = tools.filter_map(|call| self.catalog.tools.get(&call.tool));
        let paid = tools.any(|tool| tool.paid.is_some());
        let funded = definition.budget_usd.map_or(!paid, |usd| usd > 0.0);
        self.flag(
            !funded,
            "budget_usd",
            "budget_missing",
            "예산(budget_usd)은 0보다 크게 적고, 돈이 드는 도구를 쓰면 꼭 적어 주세요.",
        );
    }

    fn candidate(&mut self, role: &str, by: &Candidate, only: Option<&Stage>) {
        let provider = &by.provider;
        let Some(agent) = by.agent.as_ref().filter(|_| by.lane.is_none()) else {
            return self.flag(
                true,
                "",
                "malformed",
                "담당에는 에이전트(agent)를 꼭 적고 lane은 빼 주세요.",
            );
        };
        let sized = by.model.is_some() || by.effort.is_some();
        let unsupported = sized && !self.definition.takes_model(role);
        self.flag(
            unsupported,
            "",
            "model_needs_code_stage",
            format_args!(
                "{agent} 담당은 커밋을 내거나 검사하는 단계를 맡지 않으니 \
                모델(model)과 강도(effort)를 빼 주세요."
            ),
        );
        for s in by.model.iter().chain(&by.effort) {
            let bad = s.is_empty() || s.starts_with('-') || s.contains(char::is_whitespace);
            self.flag(
                bad,
                "",
                "malformed",
                format_args!(
                    "{agent} 담당의 모델(model)과 강도(effort)는 비우거나 띄어 \
                    쓰거나 -로 시작하지 않게 적어 주세요."
                ),
            );
        }
        let thread = (agent.clone(), provider.clone());
        let why = match self.catalog.threads.get(&thread) {
            Some(Ok(())) => return,
            Some(Err(why)) => why,
            None => "등록되지 않았어요",
        };
        let stages = self.definition.stages.iter();
        let stages = stages.filter(|stage| match only {
            Some(only) => only.id == stage.id,
            None => stage.role() == Some(role) && stage.candidates().is_none(),
        });
        let stages: Vec<_> = stages.map(|stage| &*stage.name).collect();
        let place = if stages.is_empty() {
            format!("{role} 역할")
        } else {
            format!("{} 단계", stages.join(", "))
        };
        self.flag(
            true,
            "",
            UNKNOWN,
            format_args!(
                "{place}의 {agent}/{provider} 담당은 맡을 수 없으니({why}) 다른 담당으로 바꿔 주세요."
            ),
        );
    }

    fn stage(&mut self, stage: &Stage) {
        let definition = self.definition;
        let same = |other: &&Stage| other.id == stage.id;
        let repeated = definition.stages.iter().filter(same).count() > 1;
        self.flag(
            repeated,
            "",
            "duplicate_name",
            format_args!(
                "id가 {}인 단계가 둘 이상이니 서로 다르게 적어 주세요.",
                stage.id
            ),
        );
        for need in &stage.needs {
            self.flag(
                definition.stage(need).is_none(),
                ".needs",
                UNKNOWN,
                format_args!("먼저 끝나야 하는 {need} 단계가 없으니 있는 단계로 바꿔 주세요."),
            );
        }
        let inputs = stage.needs.iter().map(|id| (".needs", id.as_str()));
        let judged = stage.judges().map(|id| (".judges", id));
        let each = definition.each(stage).map(|(id, _)| (".each", id));
        for (field, id) in inputs.chain(judged).chain(each) {
            let required = definition.stage(id).filter(|by| !by.optional());
            let missing = required.is_some_and(|by| by.level.is_some() && by.level != stage.level);
            self.flag(
                missing,
                field,
                NOT_HERE,
                format_args!(
                    "{id} 단계는 정해진 난이도에서만 하니 두 단계의 \
                    난이도(level)를 똑같이 맞추거나 {id} 단계에 optional을 켜 \
                    주세요."
                ),
            );
        }
        let near = stage.needs.iter().filter_map(|need| definition.stage(need));
        let lists = near.chain([stage]).filter_map(|near| definition.each(near));
        let mixed = lists.collect::<BTreeSet<_>>().len() > 1;
        self.flag(
            mixed,
            ".needs",
            NOT_HERE,
            "이 단계와 앞 단계들의 each가 서로 다르니 하나로 맞춰 주세요.",
        );
        match &stage.run {
            Work::Agent { agent, .. } => {
                let empty = definition.assigned(stage, agent).is_empty();
                let own = stage.candidates().is_some();
                self.flag(
                    empty && !own,
                    ".run.agent",
                    UNKNOWN,
                    format_args!("{agent} 역할을 맡을 담당이 없으니 담당을 골라 주세요."),
                );
                self.flag(
                    empty && own,
                    ".run.candidates",
                    UNKNOWN,
                    format_args!(
                        "{} 단계의 담당 후보가 비었으니 하나 이상 골라 주세요.",
                        stage.name
                    ),
                );
                if let Some(name) = &stage.resource {
                    self.flag(
                        !self.catalog.resources.contains_key(name),
                        ".resource",
                        UNKNOWN,
                        format_args!(
                            "{name} 자원은 등록되지 않았으니 등록된 자원으로 바꿔 주세요."
                        ),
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
            return self.flag(
                true,
                ".run.tool",
                UNKNOWN,
                format_args!(
                    "{} 도구는 이 작업 공간에 없으니 있는 도구로 바꿔 주세요.",
                    call.tool
                ),
            );
        };
        let per = tool.paid.as_ref().is_some_and(|price| price.per.is_some());
        let alone = per && self.definition.each(stage).is_none();
        self.flag(
            alone,
            ".run.tool",
            NOT_HERE,
            format_args!(
                "{} 도구는 항목마다 값을 매기니 each가 있는 단계에서 써 주세요.",
                call.tool
            ),
        );
        for gate in stage.judge().into_iter().flat_map(|judge| &judge.pass) {
            let unknown = !tool.measures.contains(&gate.measure);
            self.flag(
                unknown,
                ".pass",
                UNKNOWN,
                format_args!(
                    "합격 조건의 {} 값은 {} 도구가 재지 않으니 다른 측정값을 골라 주세요.",
                    gate.measure, call.tool
                ),
            );
        }
        for class in stage.on_fail.keys().filter(|class| *class != DEFAULT_CLASS) {
            let unknown = !tool.fail_classes.contains(class);
            self.flag(
                unknown,
                ".on_fail",
                UNKNOWN,
                format_args!(
                    "{} 도구에는 {class} 실패가 없으니 on_fail에서 빼 주세요.",
                    call.tool
                ),
            );
        }
        let batched = tool.batch_max.is_some_and(|most| most > 1);
        let early = batched && self.definition.early(stage).next().is_some();
        self.flag(
            early,
            ".needs",
            NOT_HERE,
            format_args!(
                "묶어서 실행하는 {} 도구는 검사 하나만 기다릴 수 없으니 그 \
                검사를 받는 단계를 기다리게 해 주세요.",
                call.tool
            ),
        );
        self.params(".run.with", call, tool);
    }

    fn params(&mut self, at: &str, call: &ToolCall, tool: &Tool) {
        for (name, value) in &call.with {
            match tool.params.get(name) {
                None => self.flag(
                    true,
                    at,
                    UNKNOWN,
                    format_args!("{} 도구에는 {name} 설정이 없으니 빼 주세요.", call.tool),
                ),
                Some(choices) if !choices.is_empty() && !choices.contains(value) => {
                    let known = choices.iter().map(Value::to_string);
                    let known = known.collect::<Vec<_>>().join(", ");
                    self.flag(
                        true,
                        at,
                        NOT_HERE,
                        format_args!(
                            "{} 도구의 {name} 설정은 다음 값 가운데 하나로 바꿔 주세요: {known}",
                            call.tool
                        ),
                    )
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
        self.flag(
            broken,
            ".each",
            NOT_HERE,
            "each에는 늘 한 번만 실행하는 단계의 data 결과물을 ‘단계.결과물’로 적어 주세요.",
        );
        let mut picks = definition.judges_of(stage).filter(|by| by.tool().is_none());
        let picker = picks
            .next()
            .filter(|by| by.level.is_none() || by.level == stage.level);
        let picked = picker.is_some() && picks.next().is_none();
        let file = maker.outputs.values().eq([&OutputKind::File]);
        let broken = stage.drafts() > 1 && !(file && picked);
        let rule = "시안을 여럿 만들려면 결과물은 파일(file) 하나로, 시안을 \
        고를 에이전트나 사람 검사 단계는 같은 난이도에 하나만 \
        두세요.";
        self.flag(broken, ".candidates", NOT_HERE, rule);
    }

    fn judge(&mut self, judge: &Judge) {
        let judged = self.definition.stage(&judge.judges);
        self.flag(
            judged.is_none(),
            ".judges",
            UNKNOWN,
            format_args!(
                "검사할 {} 단계가 없으니 있는 단계로 바꿔 주세요.",
                judge.judges
            ),
        );
        let nested = judged.is_some_and(|judged| judged.maker().is_none());
        self.flag(
            nested,
            ".judges",
            NOT_HERE,
            format_args!(
                "{} 단계는 검사 단계라 결과물이 없으니 결과물을 내는 단계를 골라 주세요.",
                judge.judges
            ),
        );
        if let Some(Criteria::Listed(listed)) = &judge.criteria {
            let ids: BTreeSet<_> = listed.iter().map(|criterion| &criterion.id).collect();
            let repeated = listed.is_empty() || ids.len() < listed.len();
            self.flag(
                repeated,
                ".criteria",
                "malformed",
                "합격 기준(criteria)은 하나 이상 적고 id를 서로 다르게 해 주세요.",
            );
        }
        if let Some(call) = &judge.skip_if {
            let tool = self.catalog.tools.get(&call.tool);
            let skips = tool.is_some_and(|tool| tool.measures.iter().any(|m| m == "skip"));
            self.flag(
                !skips,
                ".skip_if",
                UNKNOWN,
                format_args!(
                    "{} 도구로는 건너뛸지 정할 수 없으니 skip 값을 재는 도구로 바꿔 주세요.",
                    call.tool
                ),
            );
            let paid = tool.is_some_and(|tool| tool.paid.is_some());
            self.flag(
                paid,
                ".skip_if",
                NOT_HERE,
                format_args!(
                    "돈이 드는 {} 도구는 skip_if에 쓸 수 없으니 따로 단계를 만들어 주세요.",
                    call.tool
                ),
            );
            let picks = judged.is_some_and(|judged| judged.drafts() > 1);
            self.flag(
                picks,
                ".skip_if",
                NOT_HERE,
                "시안을 고르는 검사 단계는 건너뛸 수 없으니 skip_if를 빼 주세요.",
            );
            if let Some(tool) = tool {
                self.params(".skip_if.with", call, tool);
            }
        }
    }

    fn decision(&mut self, stage: &Stage, question: &Question) {
        let definition = self.definition;
        let mut targets = stage.on_fail.values();
        let keyed = targets.any(|target| definition.listed(stage, target));
        self.flag(
            keyed,
            ".on_fail",
            NOT_HERE,
            "사람이 결정하는 단계는 each가 다른 단계로 되돌릴 수 없으니 on_fail을 바꿔 주세요.",
        );
        let drafts = definition.made_by(stage).map_or(1, Stage::drafts);
        let mut written = question.options.iter();
        let passes = written.any(|option| option.result == ChoiceResult::Pass);
        let misplaced = passes == (drafts > 1);
        let rule = if passes {
            "시안이 여럿이면 시안을 고르는 것이 통과이니 통과(pass) 선택지를 빼 주세요."
        } else {
            "통과(pass) 선택지가 없으니 하나 이상 넣어 주세요."
        };
        self.flag(misplaced, ".run.decision", NOT_HERE, rule);
        let mut counts = if drafts > 1 { 1..=drafts } else { 0..=0 };
        let refused = counts.find_map(|count| {
            let names = (0..count).map(|index| format!("{index:07}a"));
            let names: Vec<_> = names.collect();
            refused(&question.ask, &question.options(names.iter()))
        });
        if let Some(code) = refused {
            self.flag(true, ".run.decision", code, question_refusal(code));
        }
        if let Some(images) = &question.images {
            let field = ".run.decision.images";
            let limited = (1..=4).contains(&images.len());
            if !limited || images.iter().collect::<BTreeSet<_>>().len() != images.len() {
                return self.flag(
                    true,
                    field,
                    "malformed",
                    "사진은 서로 다른 이름으로 1장에서 4장까지 넣어 주세요.",
                );
            }
            if let Some(maker) = definition.made_by(stage).and_then(Stage::maker) {
                for name in images {
                    match maker.outputs.get(name) {
                        None => self.flag(
                            true,
                            field,
                            UNKNOWN,
                            format_args!(
                                "검사할 단계에 {name} 결과물이 없으니 있는 파일 결과물로 \
                                바꿔 주세요."
                            ),
                        ),
                        Some(kind) if *kind != OutputKind::File => self.flag(
                            true,
                            field,
                            NOT_HERE,
                            format_args!(
                                "{name} 결과물은 파일이 아니니 파일 결과물로 바꿔 주세요."
                            ),
                        ),
                        Some(_) => {
                            let bad = name.trim().is_empty()
                                || name.contains('\0')
                                || name.encode_utf16().count() > 1024;
                            self.flag(
                                bad,
                                field,
                                "malformed",
                                "사진으로 쓸 결과물 이름은 비우지 말고 1,024자 안에서 \
                                보이는 글자로 적어 주세요.",
                            );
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
        self.split(&edges);
        for stage in &definition.stages {
            self.at = format!("stages.{}", stage.id);
            let start = stage.start();
            let before = dag::reachable(&start, &edges);
            for target in stage.on_fail.values().filter(|target| **target != stage.id) {
                let ahead = !before.contains(&*format!("{target}!"));
                self.flag(
                    ahead,
                    ".on_fail",
                    NOT_HERE,
                    format_args!(
                        "실패하면 이 단계나 앞에서 결과물을 낸 단계로만 되돌릴 수 \
                        있으니 on_fail의 {target} 단계를 바꿔 주세요."
                    ),
                );
            }
            self.subjects(stage);
        }
    }

    fn split(&mut self, edges: &HashMap<&str, Vec<&str>>) {
        let definition = self.definition;
        let makers = || {
            definition
                .stages
                .iter()
                .filter(|stage| stage.maker().is_some())
        };
        let lists = |stage: &&Stage| {
            let outputs = stage.maker().map(|maker| &maker.outputs);
            outputs.is_some_and(|outputs| outputs.contains_key(ITEMS))
        };
        let listing: Vec<_> = makers().filter(lists).collect();
        for stage in &listing {
            self.at = format!("stages.{}", stage.id);
            self.flag(
                listing.len() > 1 || !stage.splits(),
                ".outputs",
                NOT_HERE,
                "items는 일감을 나누는 단계 하나에서만 데이터로 내고, 그 단계에 optional을 켜 주세요.",
            );
        }
        let Some(splitter) = definition.splitter().filter(|_| listing.len() == 1) else {
            return;
        };
        let split = splitter.start();
        let ahead = dag::reachable(&split, edges);
        for stage in makers().filter(|stage| stage.id != splitter.id && !stage.optional()) {
            let start = stage.start();
            let followed = makers().any(|next| {
                next.id != stage.id && dag::reachable(&next.start(), edges).contains(&*start)
            });
            self.at = format!("stages.{}", stage.id);
            self.flag(
                followed && !ahead.contains(&*start),
                ".optional",
                NOT_HERE,
                format_args!(
                    "나눈 일감은 {} 단계를 건너뛰어야 하니 optional을 켜 주세요.",
                    stage.name
                ),
            );
        }
    }

    fn subjects(&mut self, stage: &Stage) {
        let definition = self.definition;
        let blamed = stage.blames();
        if stage.role().is_none() || blamed.is_empty() {
            return;
        }
        let levels: BTreeSet<_> = match &stage.level {
            Some(only) => only.iter().map(|s| Some(s.as_str())).collect(),
            None => definition
                .candidates()
                .map(|by| by.level.as_deref())
                .chain([None])
                .collect(),
        };
        let field = match stage.candidates() {
            Some(_) => ".run.candidates",
            None => ".run.agent",
        };
        let builds = definition.code_stage(stage);
        let leveled = levels.len() > 1;
        for level in levels {
            let mut judges = definition.subjects(stage, level);
            let named = judges.iter();
            let named = named.map(|(agent, provider)| format!("{agent}/{provider}"));
            let named = named.collect::<Vec<_>>().join(", ");
            let mut judged = BTreeSet::new();
            let mut makers = Vec::new();
            for maker in blamed.iter().filter_map(|id| definition.stage(id)) {
                let made = match maker.maker() {
                    Some(_) => definition.subjects(maker, level),
                    None => BTreeSet::new(),
                };
                if definition.listed(stage, &maker.id) {
                    judges = &judges - &made;
                } else if stage.judges() == Some(&maker.id) {
                    judged = made;
                } else {
                    makers.push(made);
                }
            }
            let when = match level {
                Some(level) => format!("난이도가 {level}인 일감은 "),
                None if leveled => "난이도가 없는 일감은 ".to_owned(),
                None => String::new(),
            };
            let why = if named.is_empty() {
                format!("{when}맡을 검사 담당이 없으니 난이도를 정하지 않은 담당을 넣어 주세요.")
            } else if builds {
                format!(
                    "{when}검사 담당({named})이 만든 담당과 같거나 같은 회사의 AI라 맡을 수 \
                    없으니 구현과 다른 회사의 AI를 고르거나 후보를 하나 더 넣어 주세요."
                )
            } else {
                format!("{when}검사 담당이 만든 담당({named})과 같으니 다른 담당을 골라 주세요.")
            };
            let every: BTreeSet<_> = makers.iter().flatten().copied().collect();
            let blocked = |made: Option<&(&str, &str)>| {
                let taken = |by: &(&str, &str)| {
                    made.is_some_and(|made| by == made || builds && by.1 == made.1)
                };
                let left = judges.iter().copied().filter(|by| !taken(by));
                let left: BTreeSet<_> = left.collect();
                let able = makers.iter().filter(|made| !made.is_disjoint(&left));
                left.is_subset(&every) && left.len() <= able.count()
            };
            let covered = if judged.is_empty() {
                blocked(None)
            } else {
                judged.iter().any(|made| blocked(Some(made)))
            };
            self.flag(covered, field, "judge_without_other_subject", why);
        }
    }
}

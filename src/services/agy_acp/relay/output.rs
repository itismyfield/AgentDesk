use std::collections::{BTreeMap, btree_map};

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;

use super::{Entry, Record};
use crate::services::agy_acp::{
    model::ModelOptions,
    protocol::{ToolCall, first_text, native_command_with_exit},
    rpc::{self, Inbound},
    wire::{self, SessionUpdate},
};
pub use crate::services::agy_acp::{model::SelectedModel, wire::StopReason};
use crate::services::turn_summary_line::{self, Footer, Model, Outcome};

#[derive(Debug, Deserialize)]
pub struct Cost {
    pub amount: f64,
    pub currency: String,
}

#[derive(Debug, Deserialize)]
pub struct ContextUsage {
    pub used: u64,
    pub size: u64,
    pub cost: Option<Cost>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    pub total_tokens: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub thought_tokens: Option<u64>,
    pub cached_read_tokens: Option<u64>,
    pub cached_write_tokens: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct Location {
    pub path: String,
    pub line: Option<u64>,
}

#[derive(Debug, Default)]
pub struct Tool {
    pub title: Option<String>,
    pub name: Option<String>,
    pub kind: Option<String>,
    pub status: Option<String>,
    pub locations: Vec<Location>,
    pub command: Option<String>,
    pub cwd: Option<String>,
    pub exit_code: Option<i64>,
    pub path: Option<String>,
    pub query: Option<String>,
    pub url: Option<String>,
}

impl Tool {
    fn merge(&mut self, call: ToolCall<'_>, update: &Value) {
        let native = native_command_with_exit(
            &ToolCall {
                kind: call.kind.or(self.kind.as_deref()),
                status: call.status.or(self.status.as_deref()),
                ..call
            },
            self.exit_code,
        );
        self.kind = native.kind;
        self.status = native.status;
        self.exit_code = native.exit_code;
        self.command = native.command.or(self.command.take());
        self.cwd = native.cwd.or(self.cwd.take());
        let input = |keys: &[&str]| first_text(&[(call.raw_input, keys)]).map(wire::bounded);
        self.title = call.title.map(wire::bounded).or(self.title.take());
        if let Some(name) = update["name"].as_str() {
            self.name = Some(wire::bounded(name));
        }
        let paths = [
            "AbsolutePath",
            "TargetFile",
            "SearchPath",
            "path",
            "file_path",
        ];
        self.path = input(&paths).or(self.path.take());
        self.query = input(&["Query", "Pattern", "query", "pattern"]).or(self.query.take());
        self.url = input(&["Url", "url"]).or(self.url.take());
        if let Ok(locations) = Vec::deserialize(&update["locations"]) {
            self.locations = locations;
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Activity {
    Thought(String),
    Tool(String),
}

#[derive(Debug, Default)]
pub struct TurnOutput {
    pub body: String,
    pub activity: Vec<(usize, Activity)>,
    pub tools: BTreeMap<String, Tool>,
    pub usage: Option<ContextUsage>,
    pub responses: BTreeMap<u64, (StopReason, Option<TokenUsage>)>,
    pub model: Option<SelectedModel>,
}

impl TurnOutput {
    pub fn completed_footer(
        &self,
        elapsed_ms: Option<u64>,
        started: Option<DateTime<Utc>>,
        ended: Option<DateTime<Utc>>,
    ) -> String {
        let name = self.model.as_ref().map(|model| {
            model
                .name
                .as_deref()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or(&model.id)
        });
        let context_pct = self.usage.as_ref().and_then(|usage| {
            (u128::from(usage.used) * 100)
                .checked_div(u128::from(usage.size))
                .map(|pct| pct.min(100) as u8)
        });
        turn_summary_line::render(
            Outcome::Completed,
            Footer {
                elapsed_ms,
                started,
                ended,
                model: Model {
                    name,
                    ..Model::default()
                },
                context_pct,
                ..Footer::default()
            },
        )
    }

    fn update(&mut self, update: SessionUpdate<'_>) {
        match update {
            SessionUpdate::Text(text) => self.body.push_str(&text),
            SessionUpdate::Thought(text) if !text.is_empty() => {
                self.activity
                    .push((self.body.len(), Activity::Thought(text)));
            }
            SessionUpdate::Tool(data) => {
                let call = ToolCall::from_update(data);
                if call.id.is_empty() {
                    return;
                }
                let tool = match self.tools.entry(call.id.to_owned()) {
                    btree_map::Entry::Occupied(entry) => entry.into_mut(),
                    btree_map::Entry::Vacant(entry) if data["sessionUpdate"] == "tool_call" => {
                        self.activity
                            .push((self.body.len(), Activity::Tool(entry.key().clone())));
                        entry.insert(Tool::default())
                    }
                    _ => return,
                };
                tool.merge(call, data);
            }
            SessionUpdate::Usage(data) => {
                if let Ok(usage) = ContextUsage::deserialize(data)
                    && usage.size > 0
                {
                    self.usage = Some(usage);
                }
            }
            _ => {}
        }
    }
}

pub struct SessionOutput<'a> {
    session: &'a str,
    pending: BTreeMap<u64, String>,
    options: ModelOptions,
    pub turn: TurnOutput,
}

impl<'a> SessionOutput<'a> {
    pub fn new(session: &'a str) -> Self {
        Self {
            session,
            pending: BTreeMap::new(),
            options: ModelOptions::default(),
            turn: TurnOutput::default(),
        }
    }

    fn prompting(&self) -> bool {
        self.pending
            .values()
            .any(|method| method == "session/prompt")
    }

    fn configure(&mut self, data: &Value) {
        if self.options.update(data) && self.prompting() {
            self.turn.model = self.options.selected();
        }
    }

    pub fn observe(&mut self, entry: &Entry) {
        let (sent, raw) = match &entry.record {
            Record::Accepted { action, .. } => (true, &action.raw),
            Record::Inbound { raw } => (false, raw),
            _ => return,
        };
        let Some(message) = rpc::parse(raw) else {
            return;
        };
        match message {
            Inbound::Request { id, method, params } if sent => {
                let Some(id) = id.as_u64() else { return };
                if method != "session/new" && params["sessionId"] != self.session {
                    return;
                }
                if method == "session/prompt" && !self.prompting() {
                    self.turn = TurnOutput {
                        model: self.options.selected(),
                        ..Default::default()
                    };
                }
                self.pending.insert(id, method);
            }
            Inbound::Notification { method, params } if !sent && method == "session/update" => {
                match wire::session_update(&params, self.session) {
                    Some(SessionUpdate::Config(data)) => self.configure(data),
                    Some(update) if self.prompting() => self.turn.update(update),
                    _ => {}
                }
            }
            Inbound::Response { id, outcome } if !sent => {
                let method = self.pending.remove(&id);
                let Ok(result) = outcome else { return };
                match method.as_deref() {
                    Some("session/prompt") => {
                        let tokens = TokenUsage::deserialize(&result["usage"]).ok();
                        let stop = wire::parse_stop_reason(&result);
                        self.turn.responses.insert(id, (stop, tokens));
                    }
                    Some("session/new") if result["sessionId"] == self.session => {
                        self.configure(&result)
                    }
                    Some("session/set_config_option" | "session/resume") => self.configure(&result),
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

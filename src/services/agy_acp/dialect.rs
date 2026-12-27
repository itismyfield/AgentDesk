use std::time::Duration;

use chrono::{DateTime, Datelike, Days, Local};
use serde_json::{Value, json};
use uuid::Uuid;

use super::model::{EFFORT_CONFIG, requested_effort};
use crate::domain::provider::ProviderKind;

const HALF_HOUR: Duration = Duration::from_secs(30 * 60);
pub(super) const LONG_IDLE: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Dialect {
    #[default]
    Agy,
    Claude,
    Codex,
}

pub(super) struct Adapter {
    pub(super) entry: &'static str,
    pub(super) cli_env: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Wake {
    Once(Duration),
    Repeating,
}

impl Dialect {
    pub const ALL: [Self; 3] = [Self::Agy, Self::Claude, Self::Codex];

    pub fn named(provider: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|dialect| dialect.id() == provider)
    }

    pub(super) fn of_agent(initialized: &Value) -> Self {
        match initialized["agentInfo"]["name"].as_str() {
            Some("@agentclientprotocol/claude-agent-acp") => Self::Claude,
            Some("@agentclientprotocol/codex-acp") => Self::Codex,
            _ => Self::Agy,
        }
    }

    pub const fn id(self) -> &'static str {
        match self {
            Self::Agy => "antigravity",
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Agy => "Antigravity",
            Self::Claude => "Claude",
            Self::Codex => "Codex",
        }
    }

    pub fn provider(self) -> ProviderKind {
        match self {
            Self::Agy => ProviderKind::Antigravity,
            Self::Claude => ProviderKind::Claude,
            Self::Codex => ProviderKind::Codex,
        }
    }

    pub fn streams(self) -> bool {
        self != Self::Agy
    }

    pub(super) fn exit_grace(self) -> Duration {
        Duration::from_millis(if self.streams() { 1_000 } else { 200 })
    }

    pub(super) const fn adapter(self) -> Option<Adapter> {
        match self {
            Self::Agy => None,
            Self::Claude => Some(Adapter {
                entry: "claude-agent-acp",
                cli_env: "CLAUDE_CODE_EXECUTABLE",
            }),
            Self::Codex => Some(Adapter {
                entry: "codex-acp",
                cli_env: "CODEX_PATH",
            }),
        }
    }

    pub(super) const fn minimum_cli(self) -> Option<[u64; 3]> {
        match self {
            Self::Agy => None,
            Self::Claude => Some([2, 1, 327]),
            Self::Codex => Some([0, 166, 0]),
        }
    }

    pub(super) fn withheld_env(self) -> impl Iterator<Item = String> {
        let shared: &[&str] = match self {
            Self::Agy => &[],
            Self::Claude | Self::Codex => &[
                "ANTHROPIC_API_KEY",
                "ANTHROPIC_AUTH_TOKEN",
                "OPENAI_API_KEY",
                "CLAUDECODE",
            ],
        };
        let own: &[&str] = match self {
            Self::Claude => &[
                "CLAUDE_CODE_AUTO_COMPACT_WINDOW",
                "CLAUDE_CODE_EFFORT_LEVEL",
            ],
            Self::Agy | Self::Codex => &[],
        };
        shared.iter().chain(own).map(|key| (*key).to_owned())
    }

    pub(super) fn settings<'a>(
        self,
        model: Option<&'a str>,
        effort: Option<&'a str>,
        fast: Option<bool>,
    ) -> Vec<(&'static str, Option<&'a str>)> {
        let switch = |on: bool| if on { "on" } else { "off" };
        let ultra = effort == Some("ultra");
        match self {
            Self::Agy => vec![(EFFORT_CONFIG, requested_effort(model, effort))],
            Self::Claude => vec![
                ("effort", effort.filter(|_| !ultra)),
                ("ultracode", effort.map(|_| switch(ultra))),
                ("fast", Some(switch(fast == Some(true)))),
            ],
            Self::Codex => vec![
                ("reasoning_effort", effort),
                ("fast-mode", fast.map(|on| if on { "fast" } else { "off" })),
            ],
        }
    }

    pub fn is_session_id(self, id: &str) -> bool {
        let version = if self == Self::Codex { 7 } else { 4 };
        Uuid::parse_str(id).is_ok_and(|uuid| uuid.get_version_num() == version && id.len() == 36)
    }

    pub(super) fn declare(self, mut initialize: Value) -> Value {
        if self == Self::Claude {
            initialize["clientCapabilities"]["_meta"] =
                json!({"jetbrains": {"air": {"version": 1, "capabilities": ["asyncTasks"]}}});
        }
        initialize
    }

    pub(super) fn appends_system(self, initialized: &Value) -> bool {
        let capabilities = &initialized["agentCapabilities"];
        if self.streams() {
            capabilities["sessionCapabilities"]["systemPrompt"].is_object()
        } else {
            capabilities["_meta"]["antigravity"]["systemPrompt"]["append"] == true
        }
    }

    pub(super) fn open_session(self, session: &mut Value, system: Option<&str>) {
        if let Some(mode) = self.full_access() {
            session["configOptions"] = json!([{"configId": "mode", "value": mode}]);
        }
        let Some(system) = system else { return };
        if self.streams() {
            session["systemPrompt"] =
                json!({"mode": "append", "content": [{"type": "text", "text": system}]});
        } else {
            session["_meta"] = json!({"antigravity": {"systemPrompt": {"append": system}}});
        }
    }

    pub(super) fn opened_system(self, session: &Value) -> Option<&str> {
        let system = if self.streams() {
            &session["systemPrompt"]["content"][0]["text"]
        } else {
            &session["_meta"]["antigravity"]["systemPrompt"]["append"]
        };
        system.as_str()
    }

    const fn full_access(self) -> Option<&'static str> {
        match self {
            Self::Agy => None,
            Self::Claude => Some("bypassPermissions"),
            Self::Codex => Some("agent-full-access"),
        }
    }

    pub(super) fn has_full_access(self, opened: &Value) -> bool {
        self.full_access().is_none_or(|mode| {
            opened["configOptions"].as_array().is_some_and(|options| {
                options
                    .iter()
                    .any(|option| option["id"] == "mode" && option["currentValue"] == mode)
            })
        })
    }

    pub(super) fn steer(self, prompt: &mut Value) -> &'static str {
        if !self.streams() {
            return "session/prompt";
        }
        prompt["_meta"] = json!({"steering": {"idleBehavior": "promptRequired"}});
        "_session/steering"
    }

    pub const fn idle_limit(self) -> Duration {
        match self {
            Self::Agy => LONG_IDLE,
            Self::Claude | Self::Codex => HALF_HOUR,
        }
    }

    pub(super) fn wake(self, update: &Value, now: DateTime<Local>) -> Option<Wake> {
        let input = &update["rawInput"];
        let tool = update["name"]
            .as_str()
            .or(update["_meta"]["claudeCode"]["toolName"].as_str());
        let delay = match (self, tool?) {
            (Self::Claude, "ScheduleWakeup") => {
                Duration::try_from_secs_f64(input["delaySeconds"].as_f64()?).ok()
            }
            (Self::Claude, "CronCreate") => {
                let cron = input["cron"].as_str()?;
                (input["recurring"] == false)
                    .then(|| (next_fire(cron, now)? - now).to_std().ok())
                    .flatten()
            }
            _ => return None,
        };
        Some(delay.map_or(Wake::Repeating, |delay| Wake::Once(delay + HALF_HOUR)))
    }

    pub(super) fn task(self, update: &Value) -> Option<(&str, bool)> {
        let open = match (self, update["sessionUpdate"].as_str()?) {
            (Self::Claude, "async_task_spawned") => true,
            (Self::Claude, "async_task_state_update") => !matches!(
                update["state"].as_str()?,
                "completed" | "failed" | "stopped"
            ),
            _ => return None,
        };
        Some((update["asyncTaskId"].as_str()?, open))
    }

    pub(super) fn turn_task(self, update: &Value) -> Option<bool> {
        let (id, open) = self.task(update)?;
        id.starts_with("autonomous-turn-").then_some(open)
    }

    pub(super) fn turn_over(self, update: &Value) -> bool {
        match self {
            Self::Agy => false,
            Self::Claude => update["sessionUpdate"] == "usage_update" && update["cost"].is_object(),
            Self::Codex => update["_meta"]["codex"]["threadStatus"]["type"] == "idle",
        }
    }

    pub(super) fn sent_by_subagent(self, update: &Value) -> bool {
        self == Self::Claude && update["_meta"]["claudeCode"]["parentToolUseId"].is_string()
    }
}

fn next_fire(cron: &str, now: DateTime<Local>) -> Option<DateTime<Local>> {
    let fields = cron
        .split_whitespace()
        .map(|field| match field {
            "*" => Some(None),
            pinned => pinned.parse::<u32>().ok().map(Some),
        })
        .collect::<Option<Vec<_>>>()?;
    let &[minute, hour, day, month, weekday] = fields.as_slice() else {
        return None;
    };
    let on = |field: Option<u32>, value: u32| field.is_none_or(|pinned| pinned == value);
    (0..=366).find_map(|ahead| {
        let date = now.date_naive().checked_add_days(Days::new(ahead))?;
        if !on(day, date.day())
            || !on(month, date.month())
            || !on(
                weekday.map(|pinned| pinned % 7),
                date.weekday().num_days_from_sunday(),
            )
        {
            return None;
        }
        (0..24 * 60)
            .filter(|at| on(hour, at / 60) && on(minute, at % 60))
            .filter_map(|at| {
                let at = date.and_hms_opt(at / 60, at % 60, 0)?;
                at.and_local_timezone(Local).earliest()
            })
            .find(|at| *at > now)
    })
}

#[cfg(test)]
mod tests {
    use super::super::{protocol, wire};
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn claude_and_codex_setup_carry_no_antigravity_meta() {
        let base = wire::initialize_params();
        assert_eq!(Dialect::Agy.declare(base.clone()), base);
        assert_eq!(Dialect::Codex.declare(base.clone()), base);
        let declared = Dialect::Claude.declare(base);
        assert_eq!(
            declared["clientCapabilities"]["_meta"]["jetbrains"]["air"],
            json!({"version": 1, "capabilities": ["asyncTasks"]})
        );

        for dialect in Dialect::ALL {
            let new = wire::open_params(dialect, "/w", Some("SYS"));
            let resume = protocol::resume_session_params(dialect, "s-1", "/w", None);
            assert_eq!(dialect.opened_system(&new), Some("SYS"));
            assert_eq!(dialect.opened_system(&resume), None);
            if dialect == Dialect::Agy {
                assert_eq!(
                    new,
                    json!({"cwd": "/w", "mcpServers": [],
                        "_meta": {"antigravity": {"systemPrompt": {"append": "SYS"}}}})
                );
                assert_eq!(
                    resume,
                    json!({"cwd": "/w", "mcpServers": [], "sessionId": "s-1"})
                );
                continue;
            }
            assert!(!new.to_string().contains("antigravity"), "{new}");
            let mode = json!([{"configId": "mode", "value": dialect.full_access().unwrap()}]);
            assert_eq!(
                (&new["configOptions"], &resume["configOptions"]),
                (&mode, &mode)
            );
            assert_eq!(new["systemPrompt"]["mode"], "append");
            assert!(!dialect.has_full_access(&json!({})));
        }
        let opened =
            json!({"configOptions": [{"id": "mode", "currentValue": "agent-full-access"}]});
        assert!(Dialect::Codex.has_full_access(&opened));
        assert!(!Dialect::Claude.has_full_access(&opened));
        assert!(Dialect::Agy.has_full_access(&json!({})));
    }

    #[test]
    fn codex_v7_session_id_is_accepted_and_agy_requires_v4() {
        let v4 = "7c9e6679-7425-40de-944b-e07fc1f90ae7";
        let v7 = "019b0a2c-7a3e-7c11-8b52-3f1e0d9c4a77";
        for (dialect, accepted, refused) in [
            (Dialect::Agy, v4, v7),
            (Dialect::Claude, v4, v7),
            (Dialect::Codex, v7, v4),
        ] {
            assert!(dialect.is_session_id(accepted), "{dialect:?}");
            assert!(!dialect.is_session_id(refused), "{dialect:?}");
            assert!(!dialect.is_session_id(&accepted.replace('-', "")));
        }
    }

    #[test]
    fn a_one_shot_schedule_is_held_until_it_fires() {
        let now = Local.with_ymd_and_hms(2027, 3, 8, 14, 20, 30).unwrap();
        let wake = |tool: &str, input: Value| {
            let update = json!({"_meta": {"claudeCode": {"toolName": tool}}, "rawInput": input});
            assert_eq!(Dialect::Codex.wake(&update, now), None);
            Dialect::Claude.wake(&update, now)
        };
        let cron = |cron: &str, recurring: bool| {
            wake(
                "CronCreate",
                json!({"cron": cron, "recurring": recurring, "prompt": "p"}),
            )
        };
        let until = |hours: u64, minutes: u64| {
            let ahead = Duration::from_secs((hours * 60 + minutes) * 60 - 30);
            Some(Wake::Once(ahead + HALF_HOUR))
        };
        assert_eq!(cron("30 9 9 3 *", false), until(19, 10));
        assert_eq!(cron("57 8 * * *", false), until(18, 37));
        assert_eq!(cron("0 9 * * 3", false), until(42, 40));
        assert_eq!(cron("*/5 * * * *", false), Some(Wake::Repeating));
        assert_eq!(cron("0 9 * * *", true), Some(Wake::Repeating));
        assert_eq!(
            wake("ScheduleWakeup", json!({"delaySeconds": 3000})),
            Some(Wake::Once(Duration::from_secs(3000) + HALF_HOUR))
        );
        assert_eq!(wake("Bash", json!({"command": "date"})), None);
        assert_eq!(wake("CronCreate", Value::Null), None);
    }
}

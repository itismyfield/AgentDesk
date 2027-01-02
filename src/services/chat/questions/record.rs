use super::prompt::{Answer, Prompt, refusal_line};
use crate::config::session_hosts::local_node;
use crate::db::chat_cards::app::AppCard;
use crate::db::postgres::shared_config;
use crate::domain::message_split::byte_index_at_discord_message_units;
use crate::domain::provider::ProviderKind;
use crate::domain::tool_summary::CardText::Question as QuestionText;
use crate::domain::tool_text::CardChanges;
use crate::services::agent_protocol::choice::{BUTTON_UNITS, MENU_CHARS, SurveyAnswer};
use crate::services::chat::Error;
use crate::services::chat::a2ui::OPENUI;
use crate::services::chat::watch::activity::choice_window::{ChoiceWindow, QuestionInput::Text};
use crate::services::claude_tui::hook_server::relay_receipts::fits;
use crate::services::session_host::model::BlockedKind;
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::time::Duration;
use uuid::Uuid;

pub(crate) const CHOICE: &str = "session_choice";

pub(crate) const WRITTEN: char = 'w';

pub(crate) const WRITE: &str = "직접 쓰기";

pub(crate) const DELIVERY_UNKNOWN: &str =
    "답을 보냈는지 확인하지 못했어요. 터미널을 확인해 주세요.";
pub(crate) const FIELD: &str = "answer";

pub(crate) const TIMED_OUT: &str = "10분 동안 누르지 않아 거절했어요.";

const PERMISSION_WAIT: TimeDelta = TimeDelta::minutes(10);

const REFUSAL_RETRY: TimeDelta = TimeDelta::minutes(1);

const TIMEOUT: &str = "timeout";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Open,
    Clicked,
    Sending,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Ended {
    Answered,
    Unknown,
    Withdrawn,
    ByAi,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Home {
    pub(crate) parent: u64,
    pub(crate) agent: String,
    pub(crate) created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Card {
    pub(crate) boot: Uuid,
    pub(crate) node: Option<String>,
    pub(crate) provider: String,
    pub(crate) bot: String,
    pub(crate) nonce: String,
    pub(crate) opened: Uuid,
    pub(crate) permission_window: Option<(Uuid, i64)>,
    pub(crate) guild: Option<u64>,
    pub(crate) channel: u64,
    pub(crate) message: u64,
    pub(crate) state: State,
    pub(crate) revision: u64,
    pub(crate) shown: u64,
    pub(crate) picked: Option<(usize, u64)>,
    #[serde(default)]
    pub(crate) selected: Vec<String>,
    #[serde(default)]
    pub(crate) answers: Vec<SurveyAnswer>,
    #[serde(default)]
    pub(crate) upload: Option<u64>,
    pub(crate) result: Option<String>,
    pub(crate) prompt: Prompt,
    #[serde(default)]
    pub(crate) home: Option<Home>,
    #[serde(default)]
    pub(crate) tool_question: bool,
    #[serde(default)]
    pub(crate) tool_permission: bool,
    #[serde(default)]
    pub(crate) answer_request: Option<String>,
    #[serde(default)]
    pub(crate) answered_by: Option<String>,
    #[serde(default)]
    pub(crate) ended: Option<Ended>,
    #[serde(default)]
    pub(crate) notified: Option<u64>,
    #[serde(default)]
    pub(crate) deadline: Option<DateTime<Utc>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Screen {
    Channel,
    App,
}

impl Card {
    pub(crate) fn select(
        &mut self,
        index: usize,
        user: u64,
        selected: Vec<String>,
        app: Option<&str>,
    ) {
        self.answer_request = app.map(str::to_owned);
        if let Some(next) = self.prompt.following() {
            self.answers.push(self.survey_answer(index, &selected));
            (self.prompt, self.result) = (next, None);
            self.revision += 1;
            return;
        }
        self.selected = selected;
        self.answered_by = Some(if app.is_some() { "app" } else { "discord" }.into());
        self.state = State::Clicked;
        self.picked = Some((index, user));
        self.result = Some("답을 전달하는 중이에요.".into());
        self.revision += 1;
    }

    pub(crate) fn survey_answer(&self, index: usize, selected: &[String]) -> SurveyAnswer {
        match self.prompt.choices.get(index) {
            Some(Answer::Option(_, label)) => SurveyAnswer::Picked(vec![label.clone()]),
            Some(Answer::Write) => SurveyAnswer::Written {
                written: selected.concat(),
            },
            _ => SurveyAnswer::Picked(selected.to_vec()),
        }
    }

    pub(crate) fn fits_hook(&self, text: &str) -> bool {
        if self.live_question().is_none() {
            return true;
        }
        let longest = |prompt: &Prompt| {
            let labels = prompt.choices.iter().filter_map(|choice| match choice {
                Answer::Option(_, label) => Some(json!([label])),
                Answer::Select(labels) => Some(json!(labels)),
                _ => None,
            });
            labels.max_by_key(|labels| labels.to_string().len())
        };
        let later = std::iter::successors(self.prompt.next.as_deref(), |p| p.next.as_deref());
        let mut answers: Vec<_> = self.answers.iter().map(|answer| json!(answer)).collect();
        answers.push(json!({"written":text}));
        answers.extend(later.filter_map(longest));
        fits(answers.into())
    }

    pub(crate) fn start_deadline(&mut self) {
        let permission = matches!(self.question_kind(), Some(("permission", _)));
        self.deadline = permission.then(|| Utc::now() + PERMISSION_WAIT);
    }

    pub(crate) fn refusal_due(&self) -> Option<(usize, Duration)> {
        let deny = |choice: &Answer| *choice == Answer::Deny;
        let index = self.prompt.choices.iter().position(deny)?;
        let left = self.deadline?.signed_duration_since(Utc::now());
        Some((index, left.to_std().unwrap_or_default()))
    }

    pub(crate) fn time_out(&mut self, index: usize, owner: u64) {
        self.select(index, owner, Vec::new(), None);
        self.answered_by = Some(TIMEOUT.into());
    }

    pub(crate) fn overdue(&self) -> bool {
        self.state == State::Open && self.refusal_due().is_some_and(|(_, left)| left.is_zero())
    }

    pub(crate) fn timed_out(&self) -> bool {
        self.answered_by.as_deref() == Some(TIMEOUT)
    }

    pub(crate) fn reopen(&mut self) {
        if self.deadline.is_some() && !self.timed_out() {
            self.start_deadline();
        }
        (self.state, self.picked, self.answered_by) = (State::Open, None, None);
    }

    pub(crate) fn refused(&mut self, live: bool) {
        if self.timed_out() {
            self.deadline = Some(Utc::now() + REFUSAL_RETRY);
        }
        self.reopen();
        self.revision += 1;
        self.permission_window = None;
        let what = if live {
            "답을 전달하지"
        } else {
            "키를 보내지"
        };
        self.result = Some(format!("{what} 못했어요. 다시 눌러 주세요."));
    }

    pub(crate) fn question_kind(&self) -> Option<(&'static str, &'static str)> {
        Some(match self.prompt.choices.first()? {
            Answer::Trust => ("folder_trust", "폴더 신뢰 요청"),
            Answer::Option(..) | Answer::Select(_) | Answer::Write => ("question", "질문"),
            Answer::AllowOnce | Answer::Deny => ("permission", "권한 요청"),
        })
    }

    pub(crate) fn log_answer(&self) {
        let Some((kind, _)) = self.question_kind() else {
            return;
        };
        let choice = match self
            .picked
            .and_then(|(index, _)| self.prompt.choices.get(index))
        {
            Some(Answer::AllowOnce) => "allow_once".to_owned(),
            Some(Answer::Deny) if self.timed_out() => "deny_timeout".to_owned(),
            Some(Answer::Deny) => "deny".to_owned(),
            Some(Answer::Trust) => "trust".to_owned(),
            Some(Answer::Option(number, _)) => format!("option_{number}"),
            Some(Answer::Select(_)) => "multiple".to_owned(),
            Some(Answer::Write) => "written".to_owned(),
            None => "closed_without_click".to_owned(),
        };
        let posted = self
            .home
            .as_ref()
            .map_or_else(Utc::now, |home| home.created_at);
        let elapsed_ms = (Utc::now() - posted).num_milliseconds().max(0);
        tracing::info!(parent: None, event = "choice_answered", channel_id = self.channel,
            message_id = self.message, kind, %choice, elapsed_ms, provider = %self.provider);
    }

    pub(crate) fn belongs(&self, bot: &str, provider: &ProviderKind) -> bool {
        self.bot == bot && self.provider == provider.as_str() && self.node == local_node()
    }

    pub(crate) fn blocks_input(&self) -> bool {
        self.message != 0
            && self.guild.is_some()
            && !self.prompt.choices.is_empty()
            && !self.prompt.nonblocking
    }

    pub(crate) fn token(&self) -> String {
        format!("{}-{}", self.nonce, self.message)
    }

    pub(crate) fn answer_name(&self, at: usize) -> Option<String> {
        Some(match self.prompt.choices.get(at)? {
            Answer::Option(_, label) => self.prompt.name(label).to_owned(),
            Answer::Select(_) => {
                let names = self.selected.iter().map(|label| self.prompt.name(label));
                names.collect::<Vec<_>>().join(", ")
            }
            Answer::Write => self.selected.concat(),
            Answer::AllowOnce => "이번 한 번 허용".into(),
            Answer::Deny => "거절".into(),
            Answer::Trust => "신뢰".into(),
        })
    }

    pub(crate) fn app_home(&self) -> Option<&Home> {
        let asks = self.tool_question || self.tool_permission;
        self.home
            .as_ref()
            .filter(|_| asks && !self.prompt.choices.contains(&Answer::Trust))
    }

    fn ended_reason(&self) -> Option<&'static str> {
        if self.state != State::Closed {
            return self.overdue().then_some("timed_out");
        }
        Some(match self.ended {
            Some(Ended::Answered) if self.timed_out() => "timed_out",
            Some(Ended::Answered) => "answered",
            Some(Ended::Unknown) => "unconfirmed",
            Some(Ended::ByAi) => "ended_by_ai",
            Some(Ended::Withdrawn) | None => "withdrawn",
        })
    }

    pub(crate) fn app_card(&self) -> Option<AppCard> {
        let home = self.app_home()?;
        let state = match (self.state, self.ended) {
            (State::Open, _) if self.prompt.choices.is_empty() => "view",
            (State::Open, _) if self.overdue() => "expired",
            (State::Open, _) => "open",
            (State::Clicked | State::Sending, _) => "sending",
            (State::Closed, Some(Ended::Answered)) => "answered",
            (State::Closed, Some(Ended::Unknown)) => "unknown",
            (State::Closed, Some(Ended::Withdrawn | Ended::ByAi) | None) => "withdrawn",
        };
        let undelivered = self.tool_permission && state == "withdrawn";
        let picked = self.picked.filter(|_| !undelivered);
        let answer = picked.and_then(|(at, _)| self.answer_name(at));
        let answered_by = self.answered_by.clone();
        Some(AppCard {
            card_token: self.token(),
            agent_id: home.agent.clone(),
            provider: self.provider.clone(),
            parent: home.parent as i64,
            mark: format!("{}-{state}", self.revision),
            channel_id: self.channel as i64,
            card_message_id: self.message as i64,
            kind: if state == "view" { "view" } else { "card" }.into(),
            question: None,
            snapshot: self.surface(Screen::App),
            original_snapshot: None,
            revision: self.revision as i64,
            state: state.into(),
            refused: self.result.clone().filter(|_| state == "open"),
            answered_by: answered_by.filter(|_| !undelivered && !self.timed_out()),
            answer: answer.map(|name| QuestionText.render(&name, &mut CardChanges::default())),
            answer_request: self.answer_request.clone(),
            answerable_until: self.deadline.filter(|_| self.tool_permission),
            created_at: home.created_at,
            after_turn_id: None,
            tool_question: true,
            asks: Some(if self.tool_permission {
                "permission"
            } else {
                "question"
            }),
            ended_reason: self.ended_reason(),
        })
    }

    pub(crate) fn surface(&self, screen: Screen) -> Value {
        let app = screen == Screen::App;
        let text = |id: &str, text: &str| json!({"id":id,"component":"Text","text":text});
        let named = |label: &str| {
            let label = self.prompt.name(label);
            if app {
                QuestionText.render(label, &mut CardChanges::default())
            } else {
                QuestionText.short(label).0
            }
        };
        let mut children = vec![json!("text")];
        let whole = self.prompt.whole.as_ref().filter(|_| app);
        let mut body = whole.unwrap_or(&self.prompt.text).clone();
        if !app && self.prompt.file.is_some() {
            body.push_str("\n명령 앞부분만 보여요. 전체 명령은 첨부 파일에서 확인해 주세요.");
        }
        let mut nodes = vec![text("text", &body)];
        let line = if app {
            self.prompt.note.as_deref()
        } else if self.message == 0 && !self.prompt.choices.is_empty() {
            Some("카드를 저장하고 있어요. 버튼이 켜지지 않으면 터미널에서 답해 주세요.")
        } else {
            self.result.as_deref().or(self.prompt.note.as_deref())
        };
        if let Some(line) = line {
            children.push(json!("line"));
            nodes.push(text("line", line));
        }
        if let Some(end) = self.deadline.filter(|_| !app && self.state == State::Open) {
            children.push(json!("until"));
            nodes.push(text("until", &refusal_line(end.timestamp())));
        }
        for (row, choices) in self.prompt.choices.chunks(5).enumerate() {
            let mut buttons = Vec::new();
            for (at, choice) in choices.iter().enumerate() {
                let index = row * 5 + at;
                let (label, style) = match choice {
                    Answer::Trust => ("신뢰".to_owned(), "success"),
                    Answer::AllowOnce => ("이번 한 번 허용".to_owned(), "success"),
                    Answer::Deny => ("거절".to_owned(), "danger"),
                    Answer::Write if app => {
                        let id = format!("{WRITTEN}{index}");
                        children.push(json!(id));
                        nodes.push(
                            json!({"id":id,"component":"Modal","title":WRITE,"label":WRITE,
                            "fields":[{"id":FIELD,"label":"답","multiline":true}]}),
                        );
                        continue;
                    }
                    Answer::Write => (WRITE.to_owned(), "secondary"),
                    Answer::Select(labels) => {
                        let mut options = Vec::new();
                        for (i, label) in labels.iter().enumerate() {
                            let title = format!("{}. {}", i + 1, named(label));
                            let shown = if app { usize::MAX } else { MENU_CHARS };
                            let label: String = title.chars().take(shown).collect();
                            options.push(json!({"value":i.to_string(),"label":label}));
                        }
                        nodes.push(
                            json!({"id":"0","component":"Select","variant":"multipleSelection",
                            "options":options,"value":{"@path":"/selected"}}),
                        );
                        children.push(json!("0"));
                        continue;
                    }
                    Answer::Option(number, label) => {
                        let label = format!("{number}. {}", named(label));
                        let end = if app {
                            label.len()
                        } else {
                            byte_index_at_discord_message_units(&label, BUTTON_UNITS)
                        };
                        (label[..end].to_owned(), "primary")
                    }
                };
                nodes.push(text(&format!("label{index}"), &label));
                let node = match choice {
                    Answer::Write => format!("{WRITTEN}{index}"),
                    _ => index.to_string(),
                };
                nodes.push(json!({"id":node,"component":"Button","variant":style,
                    "child":format!("label{index}"),"action":{"event":{"name":"choice"}}}));
                buttons.push(json!(node));
            }
            if buttons.is_empty() {
                continue;
            }
            children.push(json!(format!("row{row}")));
            nodes.push(json!({"id":format!("row{row}"),"component":"Row","children":buttons}));
        }
        nodes.push(
            json!({"id":"root","component":"Card","title":self.prompt.title,"children":children}),
        );
        json!({"version":"1.0","createSurface":{
            "surfaceId":"session-choice","catalogId":OPENUI,"components":nodes,"dataModel":{"selected":[]}}})
    }

    pub(crate) fn hook(&self) -> Option<&str> {
        let (_, id) = self.prompt.request.as_ref()?;
        id.starts_with("hook-v1/").then_some(id)
    }

    pub(crate) fn live_question(&self) -> Option<&str> {
        let asks = self
            .question_kind()
            .is_some_and(|(kind, _)| kind == "question");
        self.hook().filter(|_| asks)
    }

    pub(crate) fn recorded(&self) -> bool {
        self.nonce == self.opened.simple().to_string()
    }

    pub(crate) fn shows(&self, boot: Uuid, window: &ChoiceWindow, prompt: &Prompt) -> bool {
        if self.nonce != window.nonce
            || self.state == State::Open && self.prompt.file != prompt.file
        {
            return false;
        }
        if let Some((opened, stamp)) = self.permission_window
            && let Some(record) = &window.record
        {
            return (self.boot != boot || opened == window.opened)
                && prompt.reported_at == Some(stamp)
                && matches!(
                    record.kind,
                    Some(BlockedKind::Permission | BlockedKind::Question)
                )
                && !window.folder_trust();
        }
        if self.boot != boot || self.opened != window.opened {
            return matches!(self.state, State::Sending | State::Closed)
                && self.picked.is_some()
                && (((window.answers_with(Text) || window.location.is_none())
                    && self.prompt.request == prompt.request)
                    || self
                        .hook()
                        .is_some_and(|id| prompt.request.as_ref().is_some_and(|r| r.1 == id))
                    || (self.prompt.reported_at.is_some()
                        && self.prompt.reported_at == prompt.reported_at
                        && (!window.reads_screen() || self.prompt == *prompt)
                        && (self.state == State::Sending
                            || self.result.as_deref() == Some(DELIVERY_UNKNOWN))));
        }
        self.prompt.request.is_none()
            || self.prompt.request == prompt.request
                && (self.state == State::Open || self.prompt == *prompt)
    }
}

#[derive(Clone)]
pub(crate) struct Row {
    pub(crate) raw: String,
    pub(crate) card: Card,
}

impl Row {
    pub(crate) async fn load(pool: &PgPool, nonce: &str) -> Result<Option<Self>, Error> {
        let raw = shared_config::Setting(CHOICE, nonce).read(pool).await?;
        raw.map(|raw| {
            let card = serde_json::from_str(&raw)?;
            Ok(Self { raw, card })
        })
        .transpose()
    }

    pub(crate) async fn change(
        &mut self,
        pool: &PgPool,
        change: impl FnOnce(&mut Card),
    ) -> Result<bool, Error> {
        let mut card = self.card.clone();
        change(&mut card);
        let raw = serde_json::to_string(&card)?;
        let done =
            shared_config::change_choice(pool, &self.card.nonce, &self.raw, Some(&raw)).await?;
        if done {
            if self.card.state == State::Open
                && matches!(card.state, State::Clicked | State::Closed)
            {
                card.log_answer();
            }
            *self = Self { raw, card };
        }
        Ok(done)
    }
}

pub(crate) async fn app_cards(pool: &PgPool) -> Result<Vec<AppCard>, Error> {
    let rows = shared_config::app_choices(pool).await?;
    let cards = rows
        .iter()
        .filter_map(|raw| serde_json::from_str::<Card>(raw).ok());
    Ok(cards.filter_map(|card| card.app_card()).collect())
}

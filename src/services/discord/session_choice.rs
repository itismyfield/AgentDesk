use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Weak};
use std::time::Duration;

use crate::domain::ids::{ChannelId, MessageId};
use crate::services::chat::a2ui::{OPENUI, Phase, Surface};
use crate::services::chat::watch::activity::choice_window::{
    CHOICE_WINDOWS, ChoiceWindow,
    QuestionInput::{CursorAndEnter, Direct, NumberAndEnter, Text},
    TRUST, WindowQuestion, admitted_execution, channel_execution, is_trust_window_text,
    trust_window_text,
};
use adk_runtime::services::agy_acp::relay::launch::{recorded_channels, recorded_state_for};
use chrono::{DateTime, SubsecRound, Utc};
use poise::serenity_prelude::{
    self as serenity_prelude, ActionRowComponent, ApplicationId, ComponentInteraction,
    ComponentInteractionDataKind as Kind, Context, GuildId, Http, Message, ModalInteraction, User,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::task::JoinSet;
use tokio::time::Instant;
use uuid::Uuid;

use super::button_cards::app::{Input, Press as AppPress, Refused};
use super::http::{
    dispatch_channel_card, dispatch_channel_edit_as, dispatch_channel_files, is_archived_thread,
};
use super::shared_state::TurnIo;
use super::{Data, Error, SharedData, formatting::text_reply, pg_wakeup};
use crate::config::session_hosts::local_node;
use crate::db::chat_cards::app::AppCard;
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::db::postgres::shared_config;
use crate::db::projects::runs::active_project_thread;
use crate::domain::message_split::{byte_index_at_discord_message_units, discord_message_units};
use crate::domain::provider::ProviderKind;
use crate::domain::tool_summary::CardText::{
    Permission as PermissionText, Question as QuestionText,
};
use crate::domain::tool_text::CardChanges;
use crate::services::channel_roles::config_projection::{binding_provider, find_channel_binding};
use crate::services::claude_tui::composer_lock::try_with_composer_mutation_lock;
use crate::services::claude_tui::hook_server::{
    self, CHOICE_REQUESTS, ChoiceRequest, KeptChoice, choice_answer, choice_request,
    keep_choice_request, restore_choice_request, settle_choice_request,
};
use crate::services::session_host::model::{BlockedKind, Osc7501State};
use crate::services::session_host::registry::CoreExecution;
use crate::services::session_host::{HostKey, HostMutation, HostStatusObservation};

const ATTACHMENT_FAILED: &str = "전체 명령을 첨부하지 못해 거절만 가능해요.";
const INCOMPLETE: &str = "카드가 보낸 내용과 일치하는지 확인할 수 없어 거절만 가능해요.";
const COMMAND: &str = "command.txt";
const PREFIX: &str = "sc:";
const TAKEN: &str = "이미 답했거나 닫힌 선택이에요.";
const WRITTEN: char = 'w';
const WRITTEN_UNITS: usize = 4000;
const WRITE: &str = "직접 쓰기";
const FIELD: &str = "answer";
const CHOICE: &str = "session_choice";
const CONFIRM_WITHIN: Duration = Duration::from_secs(5);
const CONFIRM_EVERY: Duration = Duration::from_millis(200);
const RETRY: Duration = Duration::from_secs(3);
const SEEN_AGAIN_WITHIN: Duration = Duration::from_secs(30);

const DISCONNECTED: &str = "카드 대기가 끝났어요. 창이 남아 있으면 터미널에서 답해 주세요.";
const CODEX_UNANSWERED: &str =
    "Codex가 답을 받지 못하고 끝나 실행하지 않았어요. 필요하면 다시 요청해 주세요.";
const RESTARTED: &str = "서버가 다시 시작돼 닫았어요. 창이 남아 있으면 새 카드를 올려요.";
const DELIVERY_UNKNOWN: &str = "답을 보냈는지 확인하지 못했어요. 터미널을 확인해 주세요.";
const MOVED: &str = "물음이 바뀌었어요. 선택한 답은 보내지 않았어요.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Open,
    Clicked,
    Sending,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Ended {
    Answered,
    Unknown,
    Withdrawn,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Home {
    parent: u64,
    agent: String,
    created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Answer {
    Trust,
    AllowOnce,
    Deny,
    Option(usize, String),
    Select(Vec<String>),
    Write,
}

impl Answer {
    fn key(&self) -> Option<HostKey> {
        match self {
            Self::Trust => Some(HostKey::Enter),
            Self::AllowOnce | Self::Select(_) | Self::Write => None,
            Self::Deny => Some(HostKey::Escape),
            Self::Option(number, _) => HostKey::digit(*number),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Prompt {
    #[serde(default)]
    first_screen: bool,
    #[serde(default)]
    missing_start: bool,
    #[serde(default)]
    nonblocking: bool,
    title: String,
    text: String,
    #[serde(default)]
    whole: Option<String>,
    note: Option<String>,
    file: Option<String>,
    waiting: Option<String>,
    request: Option<(u64, String)>,
    reported_at: Option<i64>,
    kept: Option<KeptChoice>,
    choices: Vec<Answer>,
    #[serde(default)]
    names: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    down: bool,
}

impl Prompt {
    fn name<'a>(&'a self, value: &'a str) -> &'a str {
        self.names.get(value).map_or(value, String::as_str)
    }

    fn delivery_failed(&mut self, message: &str) {
        self.file = None;
        self.choices.retain(|a| *a == Answer::Deny);
        self.note = Some(message.into());
    }

    fn previous_failure(&self, stored: &Self) -> Option<&'static str> {
        if self.text != stored.text || self.request.as_ref()?.1 != stored.request.as_ref()?.1 {
            return None;
        }
        match stored.note.as_deref()? {
            ATTACHMENT_FAILED => Some(ATTACHMENT_FAILED),
            INCOMPLETE => Some(INCOMPLETE),
            _ => None,
        }
    }

    fn show_permission(&mut self, intro: String, detail: String) {
        let result = released_answer(&format!("<@{}>", u64::MAX), "이번 한 번 허용");
        let reserved = format!("### {}\n{intro}```\n\n```\n{result}", self.title);
        let room = super::a2ui::TEXT_LIMIT.saturating_sub(discord_message_units(&reserved));
        let display = if discord_message_units(&detail) > room {
            let preview = preview(&detail, room.saturating_sub(64).min(900));
            self.file = Some(detail);
            preview
        } else {
            detail
        };
        self.text = format!("{intro}```\n{display}\n```");
    }
}

fn preview(text: &str, limit: usize) -> String {
    let end = byte_index_at_discord_message_units(text, limit);
    if end == text.len() {
        text.to_owned()
    } else {
        format!("{}…", &text[..end])
    }
}

fn reason_text(reason: &str, private: bool, changes: &mut CardChanges) -> String {
    let lower = reason.to_ascii_lowercase();
    if lower.contains("shell")
        && (lower.contains("pars") || lower.contains("interpret"))
        && (lower.contains("delet") || lower.contains("remov") || lower.contains("rm "))
    {
        "셸이 명령을 어떻게 읽을지 확실하지 않아 위험한 삭제가 있는지 확인할 수 없어요.".into()
    } else if private {
        "실행 컴퓨터의 창에서 이유를 확인해 주세요.".into()
    } else {
        preview(&collapsed(&PermissionText.render(reason, changes)), 400)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Card {
    boot: Uuid,
    node: Option<String>,
    provider: String,
    bot: String,
    nonce: String,
    opened: Uuid,
    permission_window: Option<(Uuid, i64)>,
    guild: Option<u64>,
    channel: u64,
    message: u64,
    state: State,
    revision: u64,
    shown: u64,
    picked: Option<(usize, u64)>,
    #[serde(default)]
    selected: Vec<String>,
    #[serde(default)]
    upload: Option<u64>,
    result: Option<String>,
    prompt: Prompt,
    #[serde(default)]
    home: Option<Home>,
    #[serde(default)]
    tool_question: bool,
    #[serde(default)]
    answer_request: Option<String>,
    #[serde(default)]
    answered_by: Option<String>,
    #[serde(default)]
    ended: Option<Ended>,
}

fn tool_question(window: &ChoiceWindow, prompt: &Prompt) -> bool {
    let question = match &window.question {
        Some(asked) => {
            matches!(asked.request.2, ChoiceRequest::Question { .. }) && !window.reads_screen()
        }
        None => prompt.request.is_some(),
    };
    question
        && !window.first_screen
        && window
            .record
            .as_ref()
            .is_none_or(|record| record.kind != Some(BlockedKind::Permission))
}

fn collapsed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn released_answer(who: &str, choice: &str) -> String {
    format!("{who}의 ‘{choice}’ 답을 보냈지만 결과를 확인하지 못했어요. 창이 닫혔어요.")
}

fn asked_in(window: &ChoiceWindow, asked: &ChoiceRequest) -> bool {
    let (Some(record), ChoiceRequest::Question { title, options, .. }) = (&window.record, asked)
    else {
        return false;
    };
    let labels: Vec<_> = options.iter().map(|(label, _)| label.as_str()).collect();
    let answer = format!("answer: {title} ({})", labels.join(" · "));
    record.kind == Some(BlockedKind::Question) && record.says(&collapsed(&answer))
}

fn permission_window(channel: u64, live: &ChoiceWindow) -> Option<(Uuid, i64)> {
    let (_, id, request) = &live.question.as_ref()?.request;
    let ChoiceRequest::Approval {
        detail, private, ..
    } = request
    else {
        return None;
    };
    let windows = CHOICE_WINDOWS.borrow();
    let window = windows.active.get(&channel)?.as_ref()?;
    let record = window.record.as_ref()?;
    let same = if let Some(source) = &record.status_id {
        source == id
    } else {
        let (tool, command) = detail.split_once('\n')?;
        !private && record.says(&format!("approve {tool}: {command}"))
    };
    (same
        && live.location.is_some()
        && window.nonce == live.nonce
        && window.owner == live.owner
        && window.location == live.location
        && !window.first_screen
        && record.kind == Some(BlockedKind::Permission))
    .then_some((window.opened, record.window_stamp()?))
}

fn repository_scope(dir: &Path) -> Option<String> {
    use super::models::bounded_cache_file::read_regular_file_bounded;
    let pointer = |path: &Path| {
        let text = String::from_utf8(read_regular_file_bounded(path, 4096)?).ok()?;
        Some(text.trim_end_matches(['\r', '\n']).to_owned())
    };
    let dir = dir.canonicalize().ok()?;
    let work = dir
        .ancestors()
        .find(|p| p.join(".git").symlink_metadata().is_ok())?;
    let marker = work.join(".git");
    let common = if marker.symlink_metadata().ok()?.is_dir() {
        marker
    } else {
        let link = pointer(&marker)?;
        let admin = work
            .join(link.strip_prefix("gitdir: ")?)
            .canonicalize()
            .ok()?;
        let resolve = |name| admin.join(pointer(&admin.join(name))?).canonicalize().ok();
        let common = resolve("commondir")?;
        if admin.parent()? != common.join("worktrees") || resolve("gitdir")? != marker {
            return None;
        }
        common
    };
    if common.file_name()? != ".git"
        || !common.join("objects").is_dir()
        || !common.join("HEAD").is_file()
    {
        return None;
    }
    let path = common.parent()?.to_str()?;
    (!path.chars().any(char::is_control)).then(|| path.to_owned())
}

fn permission_prompt(window: &ChoiceWindow, core: &CoreExecution, project: bool) -> Option<Prompt> {
    let record = window.record.as_ref()?;
    if !window.folder_trust()
        || record.says("multiple prompts")
        || !matches!(window.owner.provider.as_str(), "claude" | "codex")
    {
        return None;
    }
    let claude = window.owner.provider == "claude";
    let mut prompt = describe(window, project)?;
    prompt.request = Some((record.window_stamp()? as u64, String::new()));
    let dir = core.working_dir()?;
    let path = dir.to_str()?;
    let node = &window.owner.owner_node;
    if !dir.is_absolute()
        || node.is_empty()
        || !PermissionText.short(node).1
        || path.chars().chain(node.chars()).any(char::is_control)
    {
        return None;
    }
    let mut changes = CardChanges::default();
    let path = PermissionText.render(path, &mut changes);
    let scope = if claude && let Some(repo) = repository_scope(&dir) {
        let repo = PermissionText.render(&repo, &mut changes);
        format!("신뢰 범위는 이 저장소 전체예요.\n```\n{repo}\n```\n")
    } else if claude {
        "저장소와 홈 폴더가 함께 포함될 수 있어요. ".into()
    } else {
        String::new()
    };
    prompt.text = format!(
        "{TRUST} 폴더 설정과 훅이 명령을 실행할 수 있어요.\n컴퓨터 {node}\n```\n{path}\n```\n{scope}{}터미널 목록에서 직접 확인할 수도 있어요.",
        changes.summary()
    );
    if !changes.unchanged_except_home() || discord_message_units(&prompt.text) > 3800 {
        return None;
    }
    prompt.down = claude;
    prompt.choices = vec![Answer::Trust, Answer::Deny];
    Some(prompt)
}

fn describe(window: &ChoiceWindow, project: bool) -> Option<Prompt> {
    use BlockedKind::*;
    if window.first_screen && window.record.is_none() {
        let text = "시작하지 못함 · Claude 시작 신호가 오지 않았어요. 실행 컴퓨터의 Claude 창에서 화면에 나온 로그인, 폴더 신뢰 또는 첫 안내 절차를 마쳐 주세요. 신호가 오면 작업을 이어 가요.";
        return project.then(|| Prompt {
            first_screen: true,
            missing_start: true,
            title: "Claude 시작 대기".into(),
            text: text.into(),
            waiting: Some(text.into()),
            ..Default::default()
        });
    }
    let record = window.record.as_ref();
    let message = record.map_or("", |r| r.message());
    let choice = window.question.as_ref().map(|q| &q.request);
    let kind = match choice {
        None if window.owner.provider == ProviderKind::Antigravity.as_str()
            && record.is_some_and(|r| r.kind == Some(Permission)) =>
        {
            return None;
        }
        Some((_, _, ChoiceRequest::Approval { .. })) => Some(Permission),
        Some(_) => Some(Question),
        None => record.and_then(|r| r.kind),
    };
    let claude = window.owner.provider == "claude";
    let (kind_name, why, action) = match kind {
        _ if !claude && !project && choice.is_none() && kind != Some(Permission) => return None,
        Some(Question) => (
            "질문",
            "선택지를 확인하지 못했어요.",
            "질문을 확인하고 답해 주세요.",
        ),
        Some(Permission) if window.folder_trust() => (
            "권한 요청",
            "폴더 설정과 훅이 명령을 실행할 수 있어요.",
            TRUST,
        ),
        Some(Permission) => (
            "권한 요청",
            "요청 이유와 선택지를 확인하지 못했어요.",
            "요청한 권한을 확인하고 직접 선택해 주세요. 작업은 `!stop`으로 멈출 수 있어요.",
        ),
        None if window.claude_dialog() => (
            "확인 요청",
            "화면에서 선택지를 확인할 수 없어요.",
            "직접 골라 주세요.",
        ),
        _ if !project && !window.first_screen => return None,
        Some(Auth) => ("로그인 요청", "계정 인증이 필요해요.", "로그인해 주세요."),
        None => (
            if window.first_screen {
                "초기 설정"
            } else {
                "확인 요청"
            },
            "어떤 확인이 필요한지 전달받지 못했어요.",
            "안내를 확인해 주세요.",
        ),
    };
    let provider = match window.owner.provider.as_str() {
        "claude" => "Claude",
        "codex" => "Codex",
        _ => "agy",
    };
    let mut prompt = Prompt {
        first_screen: window.first_screen,
        nonblocking: window.reads_screen()
            || record.is_some_and(|r| r.state != Osc7501State::Blocked),
        title: format!("{provider} {kind_name}"),
        reported_at: record
            .filter(|_| !window.answers_with(Text))
            .and_then(|r| r.window_stamp()),
        ..Default::default()
    };
    let request = choice.cloned().map(|(seq, id, ask)| (seq, id, ask, None));
    let hook = || choice_request(&window.nonce, |asked| claude && asked_in(window, asked));
    let Some((seq, id, asked, agent)) = request.or_else(hook).filter(|_| !window.first_screen)
    else {
        let mut changes = CardChanges::default();
        let terminal = if window.first_screen {
            format!("터미널 목록에서 이 대화의 {provider} 창을 열고")
        } else {
            "터미널에서".into()
        };
        let detail = if kind == Some(Auth)
            || window.folder_trust()
            || window.claude_dialog()
            || message.trim().is_empty()
        {
            String::new()
        } else {
            let status = match message
                .strip_prefix("approve ")
                .and_then(|m| m.split_once(": "))
            {
                Some(("Bash" | "execute", _)) | None => message,
                Some((tool, _)) => tool,
            };
            let display = if kind == Some(Question) {
                QuestionText
            } else {
                PermissionText
            };
            let shown = display.render(status, &mut changes);
            format!("\n```\n{}\n```", preview(&shown, 2400))
        };
        prompt.text = format!(
            "{kind_name} 단계에서 멈췄어요. {why}{detail}\n{}{terminal} {action}",
            changes.summary()
        );
        prompt.waiting = project.then(|| prompt.text.clone());
        return Some(prompt);
    };
    if let Some(agent) = agent {
        let agent = collapsed(&PermissionText.short(&agent).0);
        let who = format!("Claude의 하위 에이전트 {agent}");
        prompt.title = format!("{} · {kind_name}", who.trim_end());
    }
    prompt.request = Some((seq, id.clone()));
    match asked {
        ChoiceRequest::Permission(..) => return None,
        ChoiceRequest::Approval {
            detail,
            description,
            reason,
            directory,
            private,
            allow,
            ..
        } => {
            let mut changes = CardChanges::default();
            let detail = PermissionText.render(&detail, &mut changes);
            let mut intro = String::new();
            if let Some(what) = description.filter(|s| !s.trim().is_empty()) {
                let what = preview(&collapsed(&PermissionText.render(&what, &mut changes)), 300);
                intro.push_str(&format!("하려던 일 · {what}\n"));
            }
            if let Some(dir) = directory.filter(|s| !s.trim().is_empty()) {
                let dir = preview(&PermissionText.render(&dir, &mut changes), 300);
                intro.push_str(&format!("작업 폴더 · {dir}\n"));
            }
            if let Some(reason) = reason.as_deref().filter(|s| !s.trim().is_empty()) {
                let why = reason_text(reason, private, &mut changes);
                intro.push_str(&format!("묻는 이유 · {why}\n"));
            }
            intro.push_str(&changes.summary());
            if allow.is_some() {
                prompt.choices.push(Answer::AllowOnce);
                if private {
                    prompt.note = Some("세부 내용은 실행 컴퓨터의 창에서 볼 수 있어요.".into());
                }
            } else {
                prompt.note = Some(
                    "전체 명령이나 한 번만 허용할 선택지를 확인할 수 없어 거절만 가능해요.".into(),
                );
            }
            prompt.choices.push(Answer::Deny);
            prompt.show_permission(intro, detail);
        }
        ChoiceRequest::Question {
            title,
            options,
            multiple,
            written,
        } => {
            let mut labels = Vec::new();
            let mut terminal_only = false;
            let mut text = format!("{title}\n");
            for (at, (label, about)) in options.into_iter().enumerate() {
                let (name, detail) = if window.owner.provider == ProviderKind::Antigravity.as_str()
                    && !about.trim().is_empty()
                {
                    prompt
                        .names
                        .insert(label.clone(), QuestionText.short(&about).0);
                    (about.as_str(), "")
                } else {
                    (label.as_str(), about.as_str())
                };
                let dash = if detail.is_empty() { "" } else { " — " };
                let number = at + 1;
                text.push_str(&format!("\n{number}. {name}{dash}{detail}"));
                if multiple {
                    labels.push(label);
                } else if !window.takes_button(&label, &about) {
                    terminal_only = true;
                } else {
                    prompt.choices.push(Answer::Option(number, label));
                }
            }
            if multiple {
                prompt.choices.push(Answer::Select(labels));
            }
            let write_only = written && prompt.choices.is_empty();
            if written {
                prompt.choices.push(Answer::Write);
            }
            let mut changes = CardChanges::default();
            let shown = QuestionText.render(&text, &mut changes);
            let terminal = record.is_some() || window.location.is_some();
            let incomplete =
                terminal && text.chars().count() > 900 || discord_message_units(&shown) > 2400;
            let instruction = if multiple && record.is_some() {
                "여기선 여러 선택지를 보낼 수 없어요. 터미널에서 답해 주세요."
            } else if incomplete {
                "질문을 그대로 표시할 수 없어요. 터미널에서만 답해 주세요."
            } else {
                prompt.kept = keep_choice_request(&window.nonce, &id);
                if write_only {
                    "계속하려면 버튼을 눌러 답을 적어 주세요."
                } else if multiple {
                    "계속하려면 메뉴에서 해당하는 항목을 모두 골라 주세요."
                } else if prompt.choices.is_empty() {
                    "터미널에서 직접 골라 주세요."
                } else if terminal_only {
                    "계속하려면 아래 버튼에서 하나를 골라 주세요. 버튼이 없는 항목은 결제나 계정 확인이 필요할 수 있어 터미널에서만 골라 주세요."
                } else {
                    "계속하려면 아래 버튼에서 하나를 골라 주세요."
                }
            };
            if multiple && record.is_some() || incomplete {
                prompt.choices.clear();
            }
            let end = format!("\n{}{instruction}", changes.summary());
            let cut = preview(&shown, 2400);
            prompt.whole = (cut != shown).then(|| format!("{shown}{end}"));
            prompt.text = format!("{cut}{end}");
        }
    }
    Some(prompt)
}

pub(super) struct Access {
    shared: Arc<SharedData>,
    io: TurnIo,
}

#[derive(Debug, thiserror::Error)]
#[error("thread is closed")]
struct ClosedThread;

impl SharedData {
    pub(super) fn choice_access(self: &Arc<Self>) -> Option<Access> {
        Some(Access {
            shared: self.clone(),
            io: self.turn_io()?,
        })
    }

    pub(super) async fn permission_hook_end(
        &self,
        channel: ChannelId,
        nonce: &str,
    ) -> &'static str {
        if let Some(mailbox) = self.mailbox_peek(channel)
            && let Ok(Some(token)) = mailbox.cancel_token().await
            && let Some(stop) = token.hosted_interrupt_state()
            && stop.stop_sent.get().is_some()
            && stop
                .turn_start
                .get()
                .is_some_and(|turn| turn.execution_nonce == nonce)
        {
            crate::services::turn_summary_line::CANCELLED_MARK
        } else {
            DISCONNECTED
        }
    }
}

impl Card {
    fn select(&mut self, index: usize, user: u64, selected: Vec<String>, app: Option<&str>) {
        self.selected = selected;
        self.answer_request = app.map(str::to_owned);
        self.answered_by = Some(if app.is_some() { "app" } else { "discord" }.into());
        self.state = State::Clicked;
        self.picked = Some((index, user));
        self.result = Some("답을 전달하는 중이에요.".into());
        self.revision += 1;
    }

    fn reopen(&mut self) {
        (self.state, self.picked, self.answered_by) = (State::Open, None, None);
    }

    fn refused(&mut self, live: bool) {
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

    fn question_kind(&self) -> Option<(&'static str, &'static str)> {
        Some(match self.prompt.choices.first()? {
            Answer::Trust => ("folder_trust", "폴더 신뢰 요청"),
            Answer::Option(..) | Answer::Select(_) | Answer::Write => ("question", "질문"),
            Answer::AllowOnce | Answer::Deny => ("permission", "권한 요청"),
        })
    }

    fn log_answer(&self) {
        let Some((kind, _)) = self.question_kind() else {
            return;
        };
        let choice = match self
            .picked
            .and_then(|(index, _)| self.prompt.choices.get(index))
        {
            Some(Answer::AllowOnce) => "allow_once".to_owned(),
            Some(Answer::Deny) => "deny".to_owned(),
            Some(Answer::Trust) => "trust".to_owned(),
            Some(Answer::Option(number, _)) => format!("option_{number}"),
            Some(Answer::Select(_)) => "multiple".to_owned(),
            Some(Answer::Write) => "written".to_owned(),
            None => "closed_without_click".to_owned(),
        };
        let posted = MessageId::new(self.message).created_at();
        let elapsed_ms = (chrono::Utc::now() - posted).num_milliseconds().max(0);
        tracing::info!(parent: None, event = "choice_answered", channel_id = self.channel,
            message_id = self.message, kind, %choice, elapsed_ms, provider = %self.provider);
    }

    fn belongs(&self, bot: &str, provider: &ProviderKind) -> bool {
        self.bot == bot && self.provider == provider.as_str() && self.node == local_node()
    }

    fn blocks_input(&self) -> bool {
        self.message != 0
            && self.guild.is_some()
            && !self.prompt.choices.is_empty()
            && !self.prompt.nonblocking
    }

    async fn authorized(
        &self,
        access: &Access,
        channel: ChannelId,
        user: u64,
    ) -> Result<bool, Error> {
        Ok(self.channel == channel.get()
            && self.bot == access.shared.token_hash
            && self.guild.is_some()
            && self.guild
                == place(access, channel, &self.provider, Some(user))
                    .await?
                    .map(|place| place.guild))
    }

    fn token(&self) -> String {
        format!("{}-{}", self.nonce, self.message)
    }

    fn answer_name(&self, at: usize) -> Option<String> {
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

    fn app_home(&self) -> Option<&Home> {
        self.home.as_ref().filter(|_| self.tool_question)
    }

    fn app_card(&self) -> Option<AppCard> {
        let home = self.app_home()?;
        let state = match (self.state, self.ended) {
            (State::Open, _) if self.prompt.choices.is_empty() => "view",
            (State::Open, _) => "open",
            (State::Clicked | State::Sending, _) => "sending",
            (State::Closed, Some(Ended::Answered)) => "answered",
            (State::Closed, Some(Ended::Unknown)) => "unknown",
            (State::Closed, Some(Ended::Withdrawn) | None) => "withdrawn",
        };
        let answer = self.picked.and_then(|(at, _)| self.answer_name(at));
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
            answered_by: self.answered_by.clone(),
            answer: answer.map(|name| QuestionText.render(&name, &mut CardChanges::default())),
            answer_request: self.answer_request.clone(),
            answerable_until: None,
            created_at: home.created_at,
            after_turn_id: None,
            tool_question: true,
        })
    }

    fn surface(&self, screen: Screen) -> Value {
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
        if self.prompt.file.is_some() {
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
                            let shown = if app { usize::MAX } else { 45 };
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
                            byte_index_at_discord_message_units(&label, 80)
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

    fn body(&self) -> Result<Value, Error> {
        let surface = Surface::publication(&self.surface(Screen::Discord))?;
        let opened = self.opened.simple();
        let id = |index: &str| format!("{PREFIX}{}:{opened}:{}:{index}", self.nonce, self.revision);
        let closed = self.message == 0 || self.state != State::Open;
        let phase = if closed { Phase::Disabled } else { Phase::Live };
        let mut body = json!(surface.render_as(id, phase)?.message);
        if self.prompt.file.is_some() {
            let parts = body["components"][0]["components"]
                .as_array_mut()
                .ok_or("missing card")?;
            parts.insert(
                2,
                json!({"type":13,"file":{"url":format!("attachment://{COMMAND}")}}),
            );
        }
        Ok(body)
    }

    fn attachment(message: &Value, text: &str, uploaded: Option<u64>) -> Option<u64> {
        let parts = message["components"][0]["components"].as_array()?;
        let mut files = parts.iter().filter(|part| part["type"] == 13);
        let file = files.next()?;
        let id = file["file"]["attachment_id"].as_str()?;
        let number = id.parse::<std::num::NonZeroU64>().ok()?.get();
        let metadata = message["attachments"]
            .as_array()
            .and_then(|items| items.iter().find(|item| item["id"] == id));
        let valid = |size: &Value| size.as_u64() == Some(text.len() as u64);
        (files.next().is_none()
            && uploaded.is_none_or(|old| old == number)
            && file.get("name").is_none_or(|name| name == COMMAND)
            && file.get("size").is_none_or(valid)
            && metadata.is_none_or(|m| m["filename"] == COMMAND && valid(&m["size"]))
            && (uploaded.is_some() || file.get("size").is_some() || metadata.is_some()))
        .then_some(number)
    }

    fn incomplete(&mut self) {
        self.prompt.delivery_failed(INCOMPLETE);
        self.result = None;
        self.revision += 1;
    }

    fn delivered(&self, message: &Value) -> Result<bool, Error> {
        fn texts(body: &Value) -> impl Iterator<Item = &Value> {
            body["components"][0]["components"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|part| part["type"] == 10)
                .map(|part| &part["content"])
        }
        let expected = self.body()?;
        Ok(texts(&expected).eq(texts(message))
            && self.prompt.file.as_ref().is_none_or(|text| {
                self.upload.is_some() && Self::attachment(message, text, self.upload).is_some()
            }))
    }

    fn hook(&self) -> Option<&str> {
        let (_, id) = self.prompt.request.as_ref()?;
        id.starts_with("hook-v1/").then_some(id)
    }

    fn recorded(&self) -> bool {
        self.nonce == self.opened.simple().to_string()
    }

    fn shows(&self, boot: Uuid, window: &ChoiceWindow, prompt: &Prompt) -> bool {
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
                && record.kind == Some(BlockedKind::Permission)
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    Discord,
    App,
}

enum Reply {
    Button,
    Picked(Vec<String>),
    Written(String),
}

struct Ask<'a> {
    channel: ChannelId,
    user: u64,
    revision: u64,
    part: &'a str,
}

#[derive(Clone)]
struct Row {
    raw: String,
    card: Card,
}

impl Row {
    async fn load(pool: &PgPool, nonce: &str) -> Result<Option<Self>, Error> {
        let raw = shared_config::Setting(CHOICE, nonce).read(pool).await?;
        raw.map(|raw| {
            let card = serde_json::from_str(&raw)?;
            Ok(Self { raw, card })
        })
        .transpose()
    }

    async fn change(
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

    async fn admit(&self, access: &Access, ask: Ask<'_>) -> Result<usize, Refused> {
        let card = &self.card;
        if card.channel != ask.channel.get() {
            return Err(Refused::Unknown);
        }
        if card.state != State::Open {
            return Err(Refused::Ended);
        }
        if card.revision != ask.revision {
            return Err(Refused::Changed);
        }
        let written = ask.part.strip_prefix(WRITTEN);
        let index = written.unwrap_or(ask.part).parse::<usize>();
        let index = index.map_err(|_| Refused::Invalid)?;
        let choice = card.prompt.choices.get(index).ok_or(Refused::Invalid)?;
        if (*choice == Answer::Write) != written.is_some() {
            return Err(Refused::Invalid);
        }
        match card.authorized(access, ask.channel, ask.user).await? {
            true => Ok(index),
            false => Err(Refused::Unknown),
        }
    }

    async fn take(
        &mut self,
        pool: &PgPool,
        (index, user): (usize, u64),
        reply: Reply,
        app: Option<&str>,
    ) -> Result<bool, Refused> {
        let selected = match (&self.card.prompt.choices[index], reply) {
            (Answer::Select(options), Reply::Picked(values)) if !values.is_empty() => {
                let mut labels = Vec::new();
                for value in values {
                    let option = options
                        .iter()
                        .enumerate()
                        .find(|(at, _)| at.to_string() == value);
                    let label = option.ok_or(Refused::Invalid)?.1;
                    if labels.contains(label) {
                        return Err(Refused::Invalid);
                    }
                    labels.push(label.clone());
                }
                labels
            }
            (Answer::Write, Reply::Written(text))
                if !text.trim().is_empty() && text.encode_utf16().count() <= WRITTEN_UNITS =>
            {
                vec![text]
            }
            (Answer::Select(_) | Answer::Write, _) => return Err(Refused::Invalid),
            (_, Reply::Button) => Vec::new(),
            _ => return Err(Refused::Invalid),
        };
        Ok(self
            .change(pool, |card| card.select(index, user, selected, app))
            .await?)
    }

    async fn settle(
        &mut self,
        pool: &PgPool,
        http: &Http,
        retain: bool,
        archived: &mut bool,
    ) -> Result<bool, Error> {
        let card = &self.card;
        let pending = card.shown < card.revision;
        if pending && !*archived {
            let (channel, message) = (ChannelId::new(card.channel), MessageId::new(card.message));
            match dispatch_channel_edit_as::<Value>(http, channel, message, card.body()?).await {
                Ok(sent)
                    if card.state == State::Open
                        && card.prompt.choices.contains(&Answer::AllowOnce)
                        && !card.delivered(&sent)? =>
                {
                    self.change(pool, Card::incomplete).await?;
                    return Ok(false);
                }
                Ok(_) => {}
                Err(error) if is_archived_thread(&error) => *archived = true,
                Err(error)
                    if card.state == State::Open && super::http::is_unknown_message(&error) =>
                {
                    return Ok(
                        shared_config::change_choice(pool, &card.nonce, &self.raw, None).await?,
                    );
                }
                Err(error)
                    if super::http::is_missing_message_or_channel(&error)
                        && card.state == State::Closed => {}
                Err(error) => return Err(error.into()),
            }
        }
        if card.state == State::Closed && !retain && card.app_home().is_some() {
            let token = card.token();
            return Ok(shared_config::end_choice(pool, &card.nonce, &self.raw, &token).await?);
        }
        if card.state == State::Closed && !retain {
            return Ok(shared_config::change_choice(pool, &card.nonce, &self.raw, None).await?);
        }
        if pending && (!*archived || card.state == State::Closed) {
            self.change(pool, |card| card.shown = card.revision).await?;
        }
        Ok(false)
    }
}

struct Place {
    guild: u64,
    parent: u64,
    agent: String,
}

async fn place(
    access: &Access,
    channel: ChannelId,
    provider: &str,
    user: Option<u64>,
) -> Result<Option<Place>, Error> {
    use super::settings::bot_settings_allow_channel;
    use crate::domain::channel::ChannelKind;
    let Some(info) = access
        .io
        .channel(channel)
        .await?
        .filter(|c| c.id == channel)
    else {
        return Ok(None);
    };
    if info.closed {
        return Err(ClosedThread.into());
    }
    let parent = info.parent_id.filter(|_| info.kind == ChannelKind::Thread);
    let settings = access.shared.settings.read().await;
    if settings.owner_user_id.is_none_or(|id| id == 0)
        || user.is_some_and(|id| !settings.allows_human_input(id))
        || settings.provider.as_str() != provider
        || !(bot_settings_allow_channel(&settings, channel)
            || parent.is_some_and(|id| bot_settings_allow_channel(&settings, id)))
    {
        return Ok(None);
    }
    let Some(config) = crate::config::runtime_config_optional() else {
        return Ok(None);
    };
    let binding = |id| Some((id, find_channel_binding(&config, id, None)?));
    let bound = binding(channel).or_else(|| parent.and_then(binding));
    Ok(bound.and_then(|(id, (agent, name, config))| {
        (binding_provider(agent, name, config)? == settings.provider
            && settings
                .agent
                .as_deref()
                .is_none_or(|id| id.is_empty() || id.eq_ignore_ascii_case(&agent.id)))
        .then(|| Place {
            guild: info.guild_id,
            parent: id.get(),
            agent: agent.id.clone(),
        })
    }))
}

struct Press<'a> {
    id: &'a str,
    user: &'a User,
    guild: Option<GuildId>,
    channel: serenity_prelude::ChannelId,
    application: ApplicationId,
    message: &'a Message,
}

impl<'a> From<&'a ComponentInteraction> for Press<'a> {
    fn from(i: &'a ComponentInteraction) -> Self {
        Self {
            id: &i.data.custom_id,
            user: &i.user,
            guild: i.guild_id,
            channel: i.channel_id,
            application: i.application_id,
            message: &i.message,
        }
    }
}

async fn pressed(
    pool: &PgPool,
    access: &Access,
    i: Press<'_>,
    provider: &ProviderKind,
) -> Result<Option<(Row, usize)>, Error> {
    let fields: Vec<_> = i.id.split(':').collect();
    let ["sc", nonce, opened, revision, index] = fields.as_slice() else {
        return Ok(None);
    };
    let written = index.starts_with(WRITTEN);
    let (Ok(opened), Ok(revision)) = (opened.parse::<Uuid>(), revision.parse::<u64>()) else {
        return Ok(None);
    };
    if i.user.bot
        || i.user.system
        || i.guild.is_none()
        || i.message.channel_id != i.channel
        || !i.message.author.bot
        || i.message.webhook_id.is_some()
        || i.message.author.id.get() != i.application.get()
    {
        return Ok(None);
    }
    let Some(row) = Row::load(pool, nonce).await? else {
        return Ok(None);
    };
    let card = &row.card;
    let same_revision = if written {
        revision <= card.revision
    } else {
        card.shown == revision
    };
    let current = card.opened == opened
        && same_revision
        && card.guild == i.guild.map(|id| id.get())
        && card.message == i.message.id.get()
        && card.provider == provider.as_str();
    if !current {
        return Ok(None);
    }
    let ask = Ask {
        channel: super::ids::channel_id(i.channel),
        user: i.user.id.get(),
        revision: if written { card.revision } else { revision },
        part: index,
    };
    let admitted = row.admit(access, ask).await.ok();
    Ok(admitted.map(|index| (row, index)))
}

fn taken(answer: Result<bool, Refused>) -> Result<bool, Error> {
    match answer {
        Err(Refused::Unavailable(error)) => Err(error),
        answer => Ok(answer.unwrap_or(false)),
    }
}

pub(super) async fn app_cards(pool: &PgPool) -> Result<Vec<AppCard>, Error> {
    let rows = shared_config::app_choices(pool).await?;
    let cards = rows
        .iter()
        .filter_map(|raw| serde_json::from_str::<Card>(raw).ok());
    Ok(cards.filter_map(|card| card.app_card()).collect())
}

pub(super) async fn app_answer(
    pool: &PgPool,
    shared: &Arc<SharedData>,
    owner: u64,
    press: AppPress<'_>,
) -> Result<bool, Refused> {
    let access = shared
        .choice_access()
        .ok_or_else(|| Refused::Unavailable("discord client unavailable".into()))?;
    let (nonce, _) = press.card.rsplit_once('-').ok_or(Refused::Unknown)?;
    let row = Row::load(pool, nonce).await?;
    let mut row = row
        .filter(|row| row.card.token() == press.card)
        .ok_or(Refused::Ended)?;
    let ask = Ask {
        channel: ChannelId::new(press.channel),
        user: owner,
        revision: u64::try_from(press.revision).map_err(|_| Refused::Changed)?,
        part: press.component,
    };
    let index = row.admit(&access, ask).await?;
    let reply = match press.input {
        Input::Button => Reply::Button,
        Input::Choice { values } => Reply::Picked(values),
        Input::Form { mut values } => match values.remove(FIELD) {
            Some(Value::String(text)) if values.is_empty() => Reply::Written(text),
            _ => return Err(Refused::Invalid),
        },
    };
    row.take(pool, (index, owner), reply, Some(press.request))
        .await
}

pub(super) async fn click(
    pool: &PgPool,
    access: Option<Access>,
    i: &ComponentInteraction,
    provider: &ProviderKind,
) -> Result<bool, Error> {
    let Some(access) = access else {
        return Ok(false);
    };
    let Some((mut row, index)) = pressed(pool, &access, i.into(), provider).await? else {
        return Ok(false);
    };
    let card = &row.card;
    let channel = super::ids::channel_id(i.channel_id);
    if card.prompt.choices[index] == Answer::AllowOnce && matches!(&i.data.kind, Kind::Button) {
        let http = super::outbound::bot_http::owner_bot(&access.shared.http)?;
        let message =
            super::http::channel_message_value(&http, channel, MessageId::new(card.message)).await;
        if !message.is_ok_and(|m| card.delivered(&m).unwrap_or(false)) {
            row.change(pool, Card::incomplete).await?;
            return Ok(false);
        }
    }
    let reply = match &i.data.kind {
        Kind::Button => Reply::Button,
        Kind::StringSelect { values } => Reply::Picked(values.clone()),
        _ => return Ok(false),
    };
    taken(row.take(pool, (index, i.user.id.get()), reply, None).await)
}

pub(super) async fn component(
    ctx: &Context,
    i: &ComponentInteraction,
    data: &Data,
) -> Result<bool, Error> {
    if !i.data.custom_id.starts_with(PREFIX) {
        return Ok(false);
    }
    let writes = i
        .data
        .custom_id
        .rsplit(':')
        .next()
        .is_some_and(|index| index.starts_with(WRITTEN));
    if writes {
        let form = tokio::time::timeout(Duration::from_secs(2), write_form(i, data)).await;
        let body = match form {
            Ok(Ok(Some(form))) => form,
            other => {
                let failed = other.unwrap_or_else(|late| Err(late.into()));
                let content = receipt(failed.map(|_| false));
                json!({"type":4,"data":{"flags":64,"content":content}})
            }
        };
        ctx.http
            .create_interaction_response(i.id, &i.token, &body, Vec::new())
            .await?;
        return Ok(true);
    }
    i.defer_ephemeral(ctx).await?;
    let taken = match &data.shared.pg_pool {
        Some(pool) if ctx.http.application_id() == Some(i.application_id) => {
            click(pool, data.shared.choice_access(), i, &data.provider).await
        }
        Some(_) => Ok(false),
        None => Err("postgres unavailable".into()),
    };
    i.edit_response(ctx, text_reply::edit().content(receipt(taken)))
        .await?;
    Ok(true)
}

fn receipt(taken: Result<bool, Error>) -> &'static str {
    match taken {
        Ok(true) => "답을 전달하는 중이에요. 결과는 카드에 표시할게요.",
        Ok(false) => TAKEN,
        Err(error) => {
            tracing::warn!(%error, "session choice click unconfirmed");
            "선택을 받았는지 확인하지 못했어요. 카드를 확인해 주세요."
        }
    }
}

async fn write_form(i: &ComponentInteraction, data: &Data) -> Result<Option<Value>, Error> {
    let (Some(pool), Some(access)) = (&data.shared.pg_pool, data.shared.choice_access()) else {
        return Ok(None);
    };
    let found = pressed(pool, &access, i.into(), &data.provider).await?;
    Ok(found.map(|_| {
        json!({"type":9,"data":{"custom_id":i.data.custom_id,"title":WRITE,"components":[
            {"type":1,"components":[{"type":4,"custom_id":FIELD,"label":"답","style":2,
                "required":true,"max_length":WRITTEN_UNITS,"placeholder":"적은 답은 채널 카드에도 보여요"}]}]}})
    }))
}

pub(super) async fn modal_submit(
    ctx: &Context,
    m: &ModalInteraction,
    data: &Data,
) -> Result<bool, Error> {
    if !m.data.custom_id.starts_with(PREFIX) {
        return Ok(false);
    }
    m.defer_ephemeral(ctx).await?;
    let taken = match &data.shared.pg_pool {
        Some(pool) => write(pool, data.shared.choice_access(), m, &data.provider).await,
        None => Err("postgres unavailable".into()),
    };
    m.edit_response(ctx, text_reply::edit().content(receipt(taken)))
        .await?;
    Ok(true)
}

pub(super) async fn write(
    pool: &PgPool,
    access: Option<Access>,
    m: &ModalInteraction,
    provider: &ProviderKind,
) -> Result<bool, Error> {
    let (Some(access), Some(message)) = (access, &m.message) else {
        return Ok(false);
    };
    let text = m
        .data
        .components
        .iter()
        .flat_map(|row| &row.components)
        .find_map(|part| match part {
            ActionRowComponent::InputText(input) => input.value.clone(),
            _ => None,
        });
    let press = Press {
        id: &m.data.custom_id,
        user: &m.user,
        guild: m.guild_id,
        channel: m.channel_id,
        application: m.application_id,
        message,
    };
    let Some((text, (mut row, index))) = text.zip(pressed(pool, &access, press, provider).await?)
    else {
        return Ok(false);
    };
    let person = (index, m.user.id.get());
    taken(row.take(pool, person, Reply::Written(text), None).await)
}

#[derive(Debug)]
enum Sent {
    Busy,
    Unread,
    Changed,
    Refused,
    Pending(String, tokio::sync::mpsc::Receiver<bool>),
    Confirmed(String),
    Elsewhere,
    Delivered { released: bool },
    DeliveryUnknown,
}

impl Sent {
    fn accepted(label: &str) -> Self {
        Self::Confirmed(format!(
            "‘{}’ 답을 접수했어요.",
            QuestionText.short(label).0
        ))
    }

    async fn confirm(self) -> Self {
        let Self::Pending(name, mut written) = self else {
            return self;
        };
        match tokio::time::timeout(CONFIRM_WITHIN, written.recv()).await {
            Ok(Some(true)) => Self::accepted(&name),
            Ok(Some(false)) => Self::Refused,
            _ => Self::DeliveryUnknown,
        }
    }
}

fn send<W: FnOnce()>(
    window: &ChoiceWindow,
    card: &Card,
    at: usize,
    owner: impl FnOnce() -> Option<HostedExecution>,
    claim: impl FnOnce() -> bool,
    wake: impl FnOnce() -> Option<W>,
) -> Sent {
    let (Some((seq, id)), Some(choice)) = (&card.prompt.request, card.prompt.choices.get(at))
    else {
        return Sent::Changed;
    };
    let Some(record) = &window.record else {
        let label = match choice {
            Answer::Option(_, label) => json!(label),
            Answer::Select(_) => json!(card.selected),
            Answer::Write => json!({"written":card.selected.concat()}),
            Answer::AllowOnce => json!("allow"),
            Answer::Deny => json!("deny"),
            Answer::Trust => return Sent::Changed,
        };
        let name = card.answer_name(at).unwrap_or_default();
        let Some(execution) =
            owner().filter(|run| run.execution_nonce == window.nonce && run.owner == window.owner)
        else {
            return Sent::Changed;
        };
        if window.location.is_some() {
            if execution.location == window.location
                && execution.external().is_none()
                && claim()
                && let Some(written) = hook_server::decide(&window.nonce, *seq, id, label)
            {
                return Sent::Pending(name, written);
            }
        } else if claim()
            && let Some(turn) = recorded_state_for(card.channel, &card.provider)
            && turn.execution == window.opened
            && turn.question.as_ref() == window.question.as_ref().map(|q| &q.request)
            && turn.relay_running()
            && let Some(wake) = wake()
            && let Some(written) = turn.pick(label, wake)
        {
            return Sent::Pending(name, written);
        }
        return Sent::Changed;
    };
    let text = match choice {
        Answer::Option(_, label) if window.answers_with(Text) => Some(label.as_str()),
        _ => None,
    };
    let menu = window.reads_screen();
    let waiting = HostStatusObservation::Reported(record.clone());
    let same_report = |seen: &HostStatusObservation| {
        *seen == waiting
            && (!menu
                || matches!(seen, HostStatusObservation::Reported(status)
            if status.window_stamp() == record.window_stamp()))
    };
    let pressed = try_with_composer_mutation_lock(&window.owner.logical_key, || {
        let execution = owner().ok_or(Sent::Unread)?;
        if execution.execution_nonce != window.nonce
            || execution.owner != window.owner
            || execution.location != window.location
            || execution.external().is_some()
        {
            return Err(Sent::Changed);
        }
        let core = CoreExecution::of(&execution).ok_or(Sent::Changed)?;
        let seen = core.host().observe_status(core.session());
        if matches!(seen, HostStatusObservation::Unavailable(_)) {
            return Err(Sent::Unread);
        }
        if !same_report(&seen) {
            return Err(Sent::Changed);
        }
        let keys = || {
            if menu && let Answer::Option(number, _) = choice {
                return window.menu_keys(&core, *number);
            }
            let down = choice == &Answer::Trust && card.prompt.down;
            let first = if down {
                Some(HostKey::Down)
            } else {
                choice.key()
            };
            Ok(first.map(|first| {
                let enter = down || window.answers_with(NumberAndEnter);
                let mut keys = vec![first];
                keys.extend(enter.then_some(HostKey::Enter));
                keys
            }))
        };
        let planned = keys().map_err(|_| Sent::Unread)?;
        let planned = planned.filter(|_| claim()).ok_or(Sent::Changed)?;
        let current = || {
            let windows = CHOICE_WINDOWS.borrow();
            let same = windows.active.get(&card.channel).and_then(Option::as_ref) == Some(window);
            drop(windows);
            if !matches!(choice, Answer::Option(..)) {
                return same
                    && !hook_server::permission_open(&window.nonce)
                    && permission_prompt(window, &core, card.prompt.waiting.is_some()).as_ref()
                        == Some(&card.prompt);
            }
            if menu {
                return same
                    && !hook_server::permission_open(&window.nonce)
                    && (!window.answers_with(CursorAndEnter)
                        || keys().is_ok_and(|now| now.as_ref() == Some(&planned)));
            }
            if !same || window.question.is_some() {
                return same && window.current_question(card.channel) == Some(true);
            }
            choice_request(&window.nonce, |asked| asked_in(window, asked))
                .map(|(seq, id, ..)| (seq, id))
                == card.prompt.request
        };
        use crate::services::tui_prompt_dedupe as inputs;
        let session = (card.provider.as_str(), window.owner.logical_key.as_str());
        let nonce = card.opened.to_string();
        let at = (card.channel, window.nonce.as_str());
        if text.is_some_and(|label| !inputs::register_discord_frame(session, at, &nonce, label)) {
            return Err(Sent::Refused);
        }
        let sent = core.press_in(record.clone(), &planned, text, current);
        if text.is_some() && !matches!(sent, Some(Ok(HostMutation::Confirmed))) {
            inputs::withdraw_injected_steer(session.0, session.1, &nonce);
        }
        match sent {
            None => Err(Sent::Changed),
            Some(Ok(HostMutation::Refused(_))) => Err(Sent::Refused),
            Some(sent) => Ok((core, sent == Ok(HostMutation::Confirmed))),
        }
    });
    let (core, delivered) = match pressed.unwrap_or(Err(Sent::Busy)) {
        Ok(sent) => sent,
        Err(unsent) => return unsent,
    };
    if delivered && let Some(label) = text {
        return Sent::accepted(label);
    }
    let deadline = std::time::Instant::now() + CONFIRM_WITHIN;
    let mut released = false;
    loop {
        if !released {
            let seen = core.host().observe_status(core.session());
            use HostStatusObservation::{Exited, Reported};
            let same = same_report(&seen);
            released = !same && matches!(seen, Reported(_) | Exited);
            if same && menu && !window.claude_dialog() {
                released = matches!(window.recheck_menu(&core), Ok(None));
            }
        }
        if menu {
            if !delivered {
                return Sent::DeliveryUnknown;
            }
            if released && let Answer::Option(number, label) = choice {
                let label = QuestionText.short(label).0;
                return Sent::Confirmed(format!(
                    "‘{number}. {label}’ 선택을 보냈고 앞 메뉴가 닫혔어요."
                ));
            }
        }
        if released && let Some(answer) = choice_answer(&window.nonce, *seq, id) {
            match choice {
                Answer::Trust | Answer::AllowOnce => return Sent::DeliveryUnknown,
                Answer::Deny => return Sent::Elsewhere,
                Answer::Option(number, label) if answer.as_str() == Some(label.as_str()) => {
                    return Sent::Confirmed(format!("{number}. {}", QuestionText.short(label).0));
                }
                Answer::Option(..) if answer.is_string() => return Sent::Elsewhere,
                _ => {}
            }
        }
        if window.question.is_some() && !menu
            || released && !matches!(choice, Answer::Option(..))
            || std::time::Instant::now() >= deadline
        {
            return if delivered {
                Sent::Delivered { released }
            } else {
                Sent::DeliveryUnknown
            };
        }
        std::thread::sleep(CONFIRM_EVERY);
    }
}

struct Worker {
    shared: Arc<SharedData>,
    pool: PgPool,
    provider: ProviderKind,
    channel: u64,
    nonce: Option<String>,
    posting: Option<Card>,
    done: Option<(Uuid, Option<(u64, String)>)>,
    covered_permission: Option<(Uuid, i64)>,
    boot: Uuid,
    lost: Option<Instant>,
    preferred: Option<String>,
    archived: bool,
}

impl Worker {
    async fn seen(&self) -> Option<Option<ChoiceWindow>> {
        let ours = |window: &ChoiceWindow| window.belongs(&self.shared, &self.provider);
        let live = |run: HostedExecution, opened, request, hook: bool| ChoiceWindow {
            nonce: run.execution_nonce,
            owner: run.owner,
            location: if hook { run.location } else { None },
            first_screen: false,
            opened,
            record: None,
            question: Some(WindowQuestion {
                request,
                input: Direct,
            }),
        };
        let channel = self.channel.into();
        if let Some((nonce, request)) = hook_server::permission(
            self.provider.as_str(),
            self.channel,
            self.preferred.as_deref(),
        ) && let Some(run) =
            admitted_execution(&self.shared, &self.provider, channel, None).await
            && run.execution_nonce == nonce
            && run.location.is_some()
            && run.external().is_none()
        {
            let opened = Uuid::from_u128(request.0 as u128);
            return Some(Some(live(run, opened, request, true)));
        }
        let bot = &self.shared.token_hash;
        if let Some(turn) = recorded_state_for(self.channel, self.provider.as_str())
            && let Some(request) = turn.question
            && let Some(run) = channel_execution(&self.pool, bot, &self.provider, channel).await
            && run.execution_nonce == turn.execution.simple().to_string()
            && turn.owner.is_none_or(|o| o == run.owner)
        {
            let window = live(run, turn.execution, request, false);
            if ours(&window) {
                return Some(Some(window));
            }
        }
        let windows = CHOICE_WINDOWS.borrow();
        let window = windows.active.get(&self.channel)?;
        window.as_ref().is_none_or(ours).then(|| window.clone())
    }

    async fn step(&mut self) -> Result<Option<Duration>, Error> {
        let seen = self.seen().await;
        let window = seen.clone().flatten();
        let nonce = self.nonce.as_ref().or(window.as_ref().map(|w| &w.nonce));
        let Some(nonce) = nonce else {
            return Ok(hook_server::permission_channels(self.provider.as_str())
                .contains(&self.channel)
                .then_some(RETRY));
        };
        if let Some(card) = &self.posting {
            if card.recorded() {
                let question = serde_json::to_string(&(nonce, &card.prompt.request))?;
                sqlx::query("INSERT INTO project_events(project_id,item_uid,run_id,kind,actor,payload)
                SELECT i.project_id,i.uid,r.id,'lane_question','session_choice',
                    jsonb_build_object('question',$2::text,'turn',r.evidence->>'turn_id')
                FROM stage_runs r JOIN project_items i ON i.uid=r.item_uid
                WHERE r.state <> 'settled' AND r.evidence ? 'lane_role' AND r.evidence->>'thread_id'=$1
                AND NOT EXISTS (SELECT FROM project_events e WHERE e.run_id=r.id
                    AND e.kind='lane_question' AND e.payload->>'question'=$2)")
                .bind(self.channel.to_string()).bind(question).execute(&self.pool).await?;
            }
            shared_config::insert_choice(&self.pool, nonce, &serde_json::to_string(card)?).await?;
            super::button_cards::auto::advance(&self.pool, self.channel, chrono::Utc::now())
                .await?;
            self.posting = None;
        }
        let mut row = Row::load(&self.pool, nonce).await?;
        self.preferred = row.as_ref().and_then(|r| r.card.hook().map(str::to_owned));
        let project = window.is_some() && active_project_thread(&self.pool, self.channel).await?;
        if self.seen().await != seen {
            return Ok(Some(Duration::ZERO));
        }
        if let Some(row) = &mut row
            && row.card.state != State::Closed
            && window.as_ref().is_none_or(|w| w.nonce == row.card.nonce)
        {
            let card = &row.card;
            let old = card.boot != self.boot;
            let question = window.as_ref().and_then(|w| w.question.as_ref());
            let missing = match card.hook() {
                Some(id) => old && question.is_none_or(|q| q.request.1 != id),
                None => {
                    old && (seen.is_none()
                        || (card.recorded() || card.prompt.missing_start) && window.is_none())
                }
            };
            if missing
                && let Some(left) = SEEN_AGAIN_WITHIN
                    .checked_sub(self.lost.get_or_insert_with(Instant::now).elapsed())
            {
                self.nonce = Some(card.nonce.clone());
                return Ok(Some(left.min(RETRY)));
            }
            if let Some(w) = &window
                && (old || w.opened != card.opened && w.record.is_none())
            {
                self.resume(row, w).await?;
            }
        }
        self.lost = None;
        let prompt = self.prompt(window.as_ref(), project).await?;
        let now = window.zip(prompt);
        let http = crate::services::chat::outbound::bot_http::bot(&self.shared.http);
        let http = http.ok_or("discord client unavailable")?;
        if let Some(mut row) = row {
            self.nonce = Some(row.card.nonce.clone());
            let failed = now.as_ref().and_then(|(w, p)| {
                let failure = p.previous_failure(&row.card.prompt)?;
                let mut prompt = p.clone();
                prompt.delivery_failed(failure);
                Some((w.clone(), prompt))
            });
            let same = failed
                .as_ref()
                .or(now.as_ref())
                .filter(|(w, p)| row.card.shows(self.boot, w, p));
            if let Some((w, _)) = same
                && row.card.hook().is_some()
                && let Some(covered) = permission_window(self.channel, w)
            {
                self.covered_permission = Some(covered);
            }
            let wait = self.advance(&mut row, same, now.is_none()).await?;
            let keep = row.card.permission_window.is_some()
                || row.card.result.as_deref() == Some(DELIVERY_UNKNOWN);
            let retain = same.is_some_and(|(window, _)| window.answers_with(Text) || keep)
                || (keep && seen.is_none());
            if !row
                .settle(&self.pool, &http, retain, &mut self.archived)
                .await?
            {
                if !self.archived
                    && let Some((w, _)) = same
                    && w.location.is_none()
                    && row.card.state == State::Open
                    && row.card.shown == row.card.revision
                    && let Some(q) = &w.question
                    && let Some(turn) = recorded_state_for(self.channel, self.provider.as_str())
                    && turn.execution == w.opened
                    && turn.question.as_ref() == Some(&q.request)
                    && let Some(access) = self.shared.choice_access()
                    && place(&access, self.channel.into(), self.provider.as_str(), None)
                        .await?
                        .map(|place| place.guild)
                        == row.card.guild
                {
                    turn.permission_shown();
                }
                return Ok(Some(wait));
            }
        }
        self.nonce = None;
        let Some((window, prompt)) = now else {
            return Ok(seen.flatten().map(|_| pg_wakeup::FALLBACK));
        };
        if self.seen().await.flatten().as_ref() != Some(&window) {
            return Ok(Some(Duration::ZERO));
        }
        let answered = self.done.as_ref().is_some_and(|(opened, request)| {
            *opened == window.opened && (prompt.request.is_none() || &prompt.request == request)
        });
        let covered = prompt.request.is_none()
            && !window.folder_trust()
            && window
                .record
                .as_ref()
                .is_some_and(|r| r.kind == Some(BlockedKind::Permission))
            && prompt
                .reported_at
                .is_some_and(|stamp| self.covered_permission == Some((window.opened, stamp)));
        if !self.archived
            && !answered
            && !covered
            && let Some(access) = self.shared.choice_access()
            && let Some(server) =
                place(&access, self.channel.into(), self.provider.as_str(), None).await?
        {
            self.post(&http, window, prompt, server).await?;
            return Ok(Some(Duration::ZERO));
        }
        Ok(Some(pg_wakeup::FALLBACK))
    }

    async fn release_queue(&self, abandoned: bool) -> Result<(), Error> {
        if !crate::services::claude_tui::owner_input::pre_key_hold_enabled(self.channel) {
            return Ok(());
        }
        let channel = self.channel.into();
        let queue = self.shared.queue_persistence_context(&self.provider);
        let mailbox = self.shared.mailbox(channel);
        let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
        if mailbox
            .v2_check_kept_file(&queue, channel, move |owner| {
                owner.settle_choice_wait(now, abandoned)
            })
            .await?
            && abandoned
        {
            self.shared.owner_wake(channel);
        }
        Ok(())
    }

    async fn prompt(
        &self,
        window: Option<&ChoiceWindow>,
        project: bool,
    ) -> Result<Option<Prompt>, Error> {
        let prompt = if let Some(w) = window
            && w.record.as_ref().and_then(|r| r.kind) == Some(BlockedKind::Permission)
            && w.question.is_none()
            && let Some(run) =
                admitted_execution(&self.shared, &self.provider, self.channel.into(), Some(w)).await
            && run.execution_nonce == w.nonce
            && run.owner == w.owner
            && run.location == w.location
        {
            if w.agy_trust_notice() {
                let text = tokio::task::spawn_blocking(move || trust_window_text(&run)).await?;
                return Ok(text.map(|text| Prompt {
                    title: "agy 폴더 신뢰 확인".into(),
                    text,
                    nonblocking: true,
                    reported_at: w.record.as_ref().and_then(|r| r.window_stamp()),
                    ..Default::default()
                }));
            }
            let Some(core) = CoreExecution::of(&run) else {
                return Ok(describe(w, project));
            };
            let snapshot = w.clone();
            tokio::task::spawn_blocking(move || permission_prompt(&snapshot, &core, project))
                .await?
                .or_else(|| describe(w, project))
        } else {
            window.and_then(|w| describe(w, project))
        };
        Ok(prompt)
    }

    async fn resume(&self, row: &mut Row, window: &ChoiceWindow) -> Result<(), Error> {
        let card = &row.card;
        if card.channel != self.channel {
            return Ok(());
        }
        let project = card.prompt.waiting.is_some();
        let live = window.record.is_none();
        let hook = card.hook();
        if let Some(record) = &window.record {
            if card.state != State::Open || hook.is_some() || card.recorded() {
                return Ok(());
            }
            let at = record.window_stamp();
            let same = at.is_some() && card.prompt.reported_at == at;
            if let Some(kept) = card.prompt.kept.clone().filter(|_| same) {
                restore_choice_request(&window.nonce, kept);
            } else if !window.answers_with(Text)
                && !window.agy_trust_notice()
                && !same
                && ((!project && !window.first_screen) || card.prompt.request.is_some())
            {
                return Ok(());
            }
        }
        let Some(mut prompt) = self.prompt(Some(window), project).await? else {
            return Ok(());
        };
        if !live {
            prompt.reported_at = card.prompt.reported_at;
        }
        if let Some(failure) = prompt.previous_failure(&card.prompt) {
            prompt.delivery_failed(failure);
        }
        let request = std::mem::replace(&mut prompt.request, card.prompt.request.clone());
        let same = match (hook, live) {
            (Some(id), _) => request.as_ref().is_some_and(|r| r.1 == id),
            (None, true) => card.recorded() && request == card.prompt.request,
            (None, false) => card.prompt.kept.is_some() || request == card.prompt.request,
        };
        let notice = live
            && prompt.file.is_none()
            && card.state == State::Open
            && card.prompt.request.is_none()
            && card.prompt.title == prompt.title
            && card.prompt.choices.is_empty();
        if notice || same && prompt == card.prompt {
            prompt.request = request;
            row.change(&self.pool, |card| {
                (card.boot, card.opened) = (self.boot, window.opened);
                card.prompt = prompt;
                if card.state == State::Sending || card.state == State::Clicked && card.recorded() {
                    card.reopen();
                    card.result =
                        Some("답을 보냈는지 확인하지 못했어요. 다시 선택해 주세요.".into());
                }
                card.revision += 1;
            })
            .await?;
        }
        Ok(())
    }

    async fn post(
        &mut self,
        http: &Http,
        window: ChoiceWindow,
        prompt: Prompt,
        server: Place,
    ) -> Result<(), Error> {
        let channel = ChannelId::new(self.channel);
        if self.seen().await.flatten().as_ref() != Some(&window) {
            return Ok(());
        }
        let mut card = Card {
            tool_question: tool_question(&window, &prompt),
            home: Some(Home {
                parent: server.parent,
                agent: server.agent,
                created_at: Utc::now().trunc_subsecs(6),
            }),
            answer_request: None,
            answered_by: None,
            ended: None,
            boot: self.boot,
            node: local_node(),
            provider: self.provider.as_str().into(),
            bot: self.shared.token_hash.clone(),
            nonce: window.nonce,
            opened: window.opened,
            permission_window: None,
            guild: Some(server.guild),
            channel: self.channel,
            message: 0,
            state: State::Open,
            revision: u64::from(!prompt.choices.is_empty()),
            shown: 0,
            picked: None,
            selected: Vec::new(),
            upload: None,
            result: None,
            prompt,
        };
        let uploaded = if let Some(text) = &card.prompt.file {
            let files = vec![(COMMAND.into(), text.as_bytes().to_vec(), "text/plain")];
            let sent = dispatch_channel_files::<Value>(http, channel, card.body()?, files)
                .await
                .ok();
            card.upload = sent.as_ref().and_then(|m| Card::attachment(m, text, None));
            if card.upload.is_none() {
                card.prompt.delivery_failed(ATTACHMENT_FAILED);
            } else if let Some(message) = &sent
                && !card.delivered(message)?
            {
                card.prompt.delivery_failed(INCOMPLETE);
            }
            sent.map(serde_json::from_value).transpose()?
        } else {
            None
        };
        let message = match uploaded {
            Some(message) => message,
            None => dispatch_channel_card(http, channel, &card.body()?).await?,
        };
        if message.channel_id.get() != self.channel
            || message.guild_id.is_some_and(|id| id.get() != server.guild)
        {
            return Err("Discord card destination changed".into());
        }
        card.message = message.id.get();
        self.nonce = Some(card.nonce.clone());
        self.posting = Some(card);
        Ok(())
    }

    async fn recorded_end(&self, nonce: &str) -> Result<&'static str, Error> {
        use crate::services::session_host::{HostLiveness, registry};
        let bot = &self.shared.token_hash;
        let run = channel_execution(&self.pool, bot, &self.provider, self.channel.into()).await;
        if let Some(run) = run
            && run.execution_nonce == nonce
            && tokio::task::spawn_blocking(move || registry::recorded_liveness(&run)).await?
                == HostLiveness::DeadOrAbsent
        {
            return Ok("기다리던 실행이 끝났어요. 대화를 이어서 요청해 주세요.");
        }
        Ok("실행 상태를 확인하지 못했어요. 대화를 다시 확인해 주세요.")
    }

    async fn advance(
        &mut self,
        row: &mut Row,
        same: Option<&(ChoiceWindow, Prompt)>,
        ended: bool,
    ) -> Result<Duration, Error> {
        let idle = if same.is_some_and(|(w, _)| {
            w.record
                .as_ref()
                .is_some_and(|r| r.kind == Some(BlockedKind::Permission))
        }) {
            RETRY
        } else {
            pg_wakeup::FALLBACK
        };
        let Some((window, prompt)) = same else {
            if row.card.state != State::Closed {
                let ours = row.card.boot == self.boot;
                let recorded = row.card.recorded();
                let seen = ours && CHOICE_WINDOWS.borrow().active.contains_key(&self.channel);
                let why = match (ours, recorded || seen, row.card.state) {
                    _ if row.card.prompt.missing_start => "시작 대기가 끝났어요.",
                    _ if recorded && !ours => self.recorded_end(&row.card.nonce).await?,
                    (.., State::Sending) => DELIVERY_UNKNOWN,
                    _ if self.provider == ProviderKind::Codex
                        && row.card.hook().is_some_and(hook_server::permission_stopped) =>
                    {
                        CODEX_UNANSWERED
                    }
                    _ if row.card.hook().is_some() => {
                        self.shared
                            .permission_hook_end(self.channel.into(), &row.card.nonce)
                            .await
                    }
                    (false, ..) => RESTARTED,
                    (_, false, _) => "창을 더 확인할 수 없어 닫았어요. 터미널에서 답해 주세요.",
                    (.., State::Clicked) => MOVED,
                    _ if row.card.prompt.first_screen => {
                        "첫 화면의 확인 창이 닫혔어요. 첫 글의 전달 여부를 확인해 주세요."
                    }
                    _ if is_trust_window_text(&row.card.prompt.text) => "확인 창이 닫혔어요.",
                    _ => "카드를 누르기 전에 창이 닫혔어요. 터미널이나 일반 글로 답했을 수 있어요.",
                };
                let abandoned = ended
                    && row.card.picked.is_none()
                    && (row.card.hook().is_some() || recorded || !seen);
                let ended = match row.card.state {
                    State::Sending => Ended::Unknown,
                    _ => Ended::Withdrawn,
                };
                let result = (why.to_owned(), ended);
                self.finish(row, result, seen, abandoned).await?;
            }
            return Ok(RETRY);
        };
        match row.card.state {
            State::Open
                if row.card.prompt != *prompt
                    && !row.card.prompt.choices.contains(&Answer::Trust) =>
            {
                let prompt = prompt.clone();
                row.change(&self.pool, |card| {
                    card.tool_question = tool_question(window, &prompt);
                    (card.prompt, card.result) = (prompt, None);
                    card.revision += 1;
                })
                .await?;
                Ok(idle)
            }
            State::Clicked if self.archived => Ok(pg_wakeup::FALLBACK),
            State::Clicked if row.card.shown < row.card.revision => Ok(Duration::ZERO),
            State::Clicked => self.answer(row, window).await,
            State::Sending => {
                let result = (DELIVERY_UNKNOWN.into(), Ended::Unknown);
                self.finish(row, result, true, false).await?;
                Ok(RETRY)
            }
            State::Open | State::Closed => Ok(idle),
        }
    }

    async fn finish(
        &mut self,
        row: &mut Row,
        (result, ended): (String, Ended),
        over: bool,
        abandoned: bool,
    ) -> Result<(), Error> {
        let blocking = row.card.channel == self.channel
            && row.card.belongs(&self.shared.token_hash, &self.provider)
            && row.card.blocks_input();
        if blocking && !abandoned {
            self.release_queue(false).await?;
        }
        let closed = row
            .change(&self.pool, |card| {
                (card.state, card.ended) = (State::Closed, Some(ended));
                if card.prompt.missing_start {
                    card.prompt.title = "Claude 시작 대기 종료".into();
                    card.prompt.waiting = None;
                    card.prompt.text = result;
                    card.result = None;
                } else {
                    card.result = Some(result);
                }
                card.revision += 1;
            })
            .await?;
        if closed && blocking && abandoned && waiting(&self.shared, self.channel).await?.is_none() {
            self.release_queue(true).await?;
        }
        if closed && row.card.boot == self.boot {
            let request = row.card.prompt.request.as_ref();
            self.done = Some((row.card.opened, request.cloned()));
            if over
                && row.card.prompt.kept.is_some()
                && let Some((seq, id)) = request
            {
                settle_choice_request(&row.card.nonce, *seq, id);
            }
        }
        Ok(())
    }

    async fn answer(&mut self, row: &mut Row, window: &ChoiceWindow) -> Result<Duration, Error> {
        let (at, user) = row.card.picked.ok_or("session choice lost its pick")?;
        let channel = ChannelId::new(self.channel);
        let Some(access) = self.shared.choice_access() else {
            return Ok(RETRY);
        };
        let provider = self.provider.clone();
        let live = window.record.is_none();
        let (pool, window) = (self.pool.clone(), window.clone());
        let mut claimed = row.clone();
        let runtime = tokio::runtime::Handle::current();
        let (sent, claimed, closed) = tokio::task::spawn_blocking(move || {
            let card = claimed.card.clone();
            let shared = &access.shared;
            let bot = &shared.token_hash;
            let owner = || {
                if window.location.is_none() {
                    runtime.block_on(channel_execution(&pool, bot, &provider, channel))
                } else {
                    let current = admitted_execution(shared, &provider, channel, Some(&window));
                    runtime.block_on(current)
                }
            };
            let mut permission = None;
            let mut closed = false;
            let claim = || {
                let allowed = runtime.block_on(card.authorized(&access, channel, user));
                closed = allowed
                    .as_ref()
                    .is_err_and(|error| error.is::<ClosedThread>());
                if !allowed.unwrap_or(false) {
                    return false;
                }
                permission = permission_window(card.channel, &window);
                let claim = claimed.change(&pool, |card| card.state = State::Sending);
                runtime.block_on(claim).unwrap_or(false)
            };
            let wake = || Some(|| (access.io.replay.wake)(shared, channel.get()));
            let sent = send(&window, &card, at, owner, claim, wake);
            if matches!(sent, Sent::Confirmed(_) | Sent::Pending(..)) {
                claimed.card.permission_window = permission;
            }
            (sent, claimed, closed)
        })
        .await?;
        if closed {
            return Err(ClosedThread.into());
        }
        *row = claimed;
        let sent = sent.confirm().await;
        let lane = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT FROM stage_runs WHERE evidence ? 'lane_role' AND evidence->>'thread_id'=$1)"
        ).bind(self.channel.to_string()).fetch_one(&self.pool).await?;
        let who = if lane {
            "사용자".to_owned()
        } else {
            format!("<@{user}>")
        };
        let released = matches!(sent, Sent::Delivered { released: true });
        let ended = match &sent {
            Sent::Confirmed(_) | Sent::Delivered { released: true } => Ended::Answered,
            Sent::Changed | Sent::Elsewhere => Ended::Withdrawn,
            _ => Ended::Unknown,
        };
        let result = match sent {
            Sent::Busy => return Ok(CONFIRM_EVERY),
            Sent::Unread => return Ok(RETRY),
            Sent::Refused => {
                row.change(&self.pool, |card| card.refused(live)).await?;
                return Ok(pg_wakeup::FALLBACK);
            }
            Sent::Changed => MOVED.to_owned(),
            Sent::Confirmed(what) => format!("{who}: {what}"),
            Sent::Elsewhere => "다른 곳에서 먼저 답했어요.".to_owned(),
            Sent::Pending(..) | Sent::DeliveryUnknown => DELIVERY_UNKNOWN.into(),
            Sent::Delivered { released: true } => {
                let choice = match &row.card.prompt.choices[at] {
                    Answer::Trust => "신뢰",
                    Answer::Deny => "거절",
                    Answer::AllowOnce => "이번 한 번 허용",
                    Answer::Option(..) | Answer::Select(_) | Answer::Write => "선택",
                };
                released_answer(&who, choice)
            }
            Sent::Delivered { released: false } => {
                format!("{who}의 답을 보냈지만 결과를 확인하지 못했어요. 터미널을 확인해 주세요.")
            }
        };
        let result = if row.card.prompt.first_screen
            && row.card.prompt.choices.get(at) == Some(&Answer::Deny)
            && released
        {
            format!("{result} 첫 글은 전달되지 않았어요.")
        } else {
            result
        };
        self.finish(row, (result, ended), true, false).await?;
        Ok(RETRY)
    }

    async fn run(mut self) {
        let mut windows = CHOICE_WINDOWS.subscribe();
        let mut requests = CHOICE_REQUESTS.subscribe();
        let mut clicks = pg_wakeup::subscribe(&self.pool, pg_wakeup::Topic::SessionChoice);
        let mut activity = pg_wakeup::subscribe_thread(&self.pool, self.channel);
        loop {
            if !self.archived {
                activity.begin_read();
            }
            windows.borrow_and_update();
            requests.borrow_and_update();
            clicks.begin_read();
            let wait = match self.step().await {
                Ok(None) => return,
                Ok(Some(wait)) => wait,
                Err(error)
                    if error.is::<ClosedThread>()
                        || error.downcast_ref().is_some_and(is_archived_thread) =>
                {
                    self.archived = true;
                    pg_wakeup::FALLBACK
                }
                Err(error) => {
                    tracing::warn!(%error, channel_id = self.channel, "session choice deferred");
                    RETRY
                }
            };
            tokio::select! {
                _ = windows.changed() => {}
                _ = requests.changed() => {}
                () = clicks.changed() => {}
                () = activity.changed(), if self.archived => self.archived = false,
                () = tokio::time::sleep_until(Instant::now() + wait) => {}
            }
        }
    }
}

async fn stored_cards(
    pool: &PgPool,
    bot: &str,
    provider: &ProviderKind,
) -> Result<Vec<Card>, Error> {
    let rows = shared_config::choices(pool).await?;
    Ok(rows
        .iter()
        .filter_map(|raw| serde_json::from_str::<Card>(raw).ok())
        .filter(|card| card.belongs(bot, provider))
        .collect())
}

pub(super) async fn waiting(shared: &SharedData, channel: u64) -> Result<Option<String>, String> {
    let Some(pool) = &shared.pg_pool else {
        return Ok(None);
    };
    let cards = stored_cards(pool, &shared.token_hash, &shared.provider)
        .await
        .map_err(|e| e.to_string())?;
    Ok(cards.into_iter().find_map(|card| {
        if card.channel != channel || card.state == State::Closed || !card.blocks_input() {
            return None;
        }
        let (_, question) = card.question_kind()?;
        let link = format!("https://discord.com/channels/{}/{channel}/{}", card.guild?, card.message);
        if card.state != State::Open {
            return Some(format!("[위 {question}]({link})에 보낸 답을 확인하고 있어요."));
        }
        Some(format!("답을 기다리고 있어요. [위 {question}]({link})에 먼저 답해 주세요. 답하면 글을 자동으로 전달해요."))
    }))
}

pub(super) async fn follow(shared: Weak<SharedData>, provider: ProviderKind) {
    let mut windows = CHOICE_WINDOWS.subscribe();
    let mut requests = CHOICE_REQUESTS.subscribe();
    let mut serving: HashMap<tokio::task::Id, u64> = HashMap::new();
    let mut workers = JoinSet::new();
    let boot = Uuid::new_v4();
    let mut pending: HashMap<_, _> = loop {
        let Some(data) = shared.upgrade() else { return };
        let Some(pool) = &data.pg_pool else { return };
        match stored_cards(pool, &data.token_hash, &provider).await {
            Ok(cards) => {
                break cards
                    .into_iter()
                    .map(|card| (card.channel, Some(card.nonce)))
                    .collect();
            }
            Err(error) => tracing::warn!(%error, "session choice recovery deferred"),
        }
        drop(data);
        tokio::time::sleep(pg_wakeup::FALLBACK).await;
    };
    loop {
        let Some(data) = shared.upgrade() else { return };
        let Some(pool) = &data.pg_pool else { return };
        requests.borrow_and_update();
        let active = |w: &ChoiceWindow| w.belongs(&data, &provider);
        for channel in hook_server::permission_channels(provider.as_str()) {
            pending.entry(channel).or_insert(None);
        }
        {
            for channel in recorded_channels() {
                if recorded_state_for(channel, provider.as_str()).is_some_and(|s| {
                    s.question.is_some()
                        && s.owner.as_ref().is_none_or(|o| {
                            o.provider == provider.as_str()
                                && o.discord_token_hash == data.token_hash
                        })
                }) {
                    pending.entry(channel).or_insert(None);
                }
            }
        }
        for (&channel, window) in &windows.borrow_and_update().active {
            if window.as_ref().is_some_and(active) {
                pending.entry(channel).or_insert(None);
            }
        }
        for (channel, nonce) in pending.drain() {
            if serving.values().any(|known| *known == channel) {
                continue;
            }
            let worker = Worker {
                boot,
                shared: data.clone(),
                pool: pool.clone(),
                provider: provider.clone(),
                channel,
                nonce,
                posting: None,
                done: None,
                covered_permission: None,
                lost: None,
                preferred: None,
                archived: false,
            };
            serving.insert(workers.spawn(worker.run()).id(), channel);
        }
        drop(data);
        tokio::select! {
            _ = requests.changed() => {},
            changed = windows.changed() => if changed.is_err() { return },
            Some(ended) = workers.join_next_with_id() => {
                let id = match ended {
                    Ok((id, ())) => id,
                    Err(error) => {
                        tracing::error!(%error, "session choice worker failed");
                        error.id()
                    }
                };
                serving.remove(&id);
            }
        }
    }
}

pub(super) fn spawn(shared: &Arc<SharedData>, provider: &ProviderKind) {
    if matches!(
        provider,
        ProviderKind::Claude | ProviderKind::Codex | ProviderKind::Antigravity
    ) && shared.pg_pool.is_some()
    {
        let follow = follow(Arc::downgrade(shared), provider.clone());
        super::task_supervisor::spawn_observed("session_choice", follow);
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in crate::services::chat) fn agy_pick(
        channel: u64,
        run: &HostedExecution,
    ) -> impl Future<Output = ()> + use<> {
        let turn = recorded_state_for(channel, "antigravity").unwrap();
        let window = ChoiceWindow {
            first_screen: false,
            opened: turn.execution,
            nonce: run.execution_nonce.clone(),
            owner: run.owner.clone(),
            location: None,
            record: None,
            question: Some(WindowQuestion {
                request: turn.question.unwrap(),
                input: Direct,
            }),
        };
        let mut card = Card {
            boot: Uuid::new_v4(),
            node: None,
            provider: window.owner.provider.clone(),
            bot: window.owner.discord_token_hash.clone(),
            nonce: window.nonce.clone(),
            opened: window.opened,
            permission_window: None,
            guild: Some(1),
            channel,
            message: 1,
            state: State::Open,
            revision: 1,
            shown: 1,
            picked: None,
            selected: vec![],
            upload: None,
            result: None,
            prompt: describe(&window, false).unwrap(),
            home: None,
            tool_question: true,
            answer_request: None,
            answered_by: None,
            ended: None,
        };
        let rendered = card.body().unwrap().to_string();
        assert!(rendered.contains(r#""label":"2. Blue""#), "{rendered}");
        assert!(!rendered.contains("The agent has a question.") && !rendered.contains("1. 1"));
        card.select(1, 77, vec![], None);
        let sending = card.body().unwrap().to_string();
        assert!(sending.contains("전달하는 중") && !sending.contains("접수"));
        let sent = send(
            &window,
            &card,
            1,
            || Some(run.clone()),
            || true,
            || Some(|| {}),
        );
        async move {
            let Sent::Confirmed(message) = sent.confirm().await else {
                panic!("missing write receipt")
            };
            assert_eq!(message, "‘Blue’ 답을 접수했어요.");
        }
    }
}

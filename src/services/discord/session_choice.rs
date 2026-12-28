use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::Duration;

use adk_discord::services::discord::a2ui::{OPENUI, Phase, Surface};
use adk_discord::services::discord::turn_presence::activity::choice_window::{
    CHOICE_WINDOWS, ChoiceWindow, admitted_execution,
};
use poise::serenity_prelude::{ChannelId, ComponentInteraction, Context, Http, MessageId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::task::JoinSet;
use tokio::time::Instant;
use uuid::Uuid;

use super::http::{dispatch_channel_card, dispatch_channel_edit};
use super::{Data, Error, SharedData, pg_wakeup, session_runtime, text_reply};
use crate::config::session_hosts::local_node;
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::services::channel_roles::config_projection::channel_has_agent_binding;
use crate::services::claude_tui::composer_lock::try_with_composer_mutation_lock;
use crate::services::claude_tui::hook_server::{
    CHOICE_REQUESTS, ChoiceRequest, KeptChoice, choice_answer, choice_request, keep_choice_request,
    restore_choice_request, settle_choice_request,
};
use crate::services::provider::ProviderKind;
use crate::services::session_host::model::BlockedKind;
use crate::services::session_host::registry::CoreExecution;
use crate::services::session_host::{HostKey, HostMutation, HostStatusObservation};
use crate::utils::redact::redact_known_secrets;

const PREFIX: &str = "sc:";
const KEY: &str = "session_choice:";
const SHOWN_CHARS: usize = 900;
const LONG_PROMPT: &str = "permission prompt";
const CONFIRM_WITHIN: Duration = Duration::from_secs(5);
const CONFIRM_EVERY: Duration = Duration::from_millis(200);
const RETRY: Duration = Duration::from_secs(3);
const SEEN_AGAIN_WITHIN: Duration = Duration::from_secs(30);

const RESTARTED: &str = "서버가 다시 시작돼 닫았어요. 창이 남아 있으면 새 카드를 올려요.";
const DELIVERY_UNKNOWN: &str = "답을 보냈는지 확인하지 못했어요. 터미널을 확인해 주세요.";
const MOVED: &str = "누른 답을 보내기 전에 창이 바뀌어 보내지 않았어요.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Open,
    Clicked,
    Sending,
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Answer {
    AllowOnce,
    Deny,
    Option(usize, String),
}

impl Answer {
    fn key(&self) -> Option<HostKey> {
        match self {
            Self::AllowOnce => HostKey::digit(1),
            Self::Deny => Some(HostKey::Escape),
            Self::Option(number, _) => HostKey::digit(*number),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Prompt {
    title: String,
    text: String,
    note: Option<String>,
    waiting: Option<String>,
    request: Option<(u64, String)>,
    reported_at: Option<i64>,
    kept: Option<KeptChoice>,
    choices: Vec<Answer>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Card {
    boot: Uuid,
    node: Option<String>,
    provider: String,
    bot: String,
    nonce: String,
    opened: Uuid,
    guild: Option<u64>,
    channel: u64,
    message: u64,
    state: State,
    revision: u64,
    shown: u64,
    picked: Option<(usize, u64)>,
    result: Option<String>,
    prompt: Prompt,
}

fn collapsed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn asked_in(window: &ChoiceWindow, asked: &ChoiceRequest) -> bool {
    let record = &window.record;
    match asked {
        ChoiceRequest::Permission(tool, target) => {
            let label = if tool == "Edit" { "Update" } else { tool };
            record.kind == Some(BlockedKind::Permission)
                && (record.says(&format!("approve {label}: {}", collapsed(target)))
                    || (tool == "Bash"
                        && target.chars().count() > SHOWN_CHARS
                        && record.says(LONG_PROMPT)))
        }
        ChoiceRequest::Question { title, options } => {
            let labels: Vec<_> = options.iter().map(|(label, _)| label.as_str()).collect();
            let answer = format!("answer: {title} ({})", labels.join(" · "));
            record.kind == Some(BlockedKind::Question) && record.says(&collapsed(&answer))
        }
    }
}

fn unseen(c: char) -> bool {
    (c.is_control() && !matches!(c, '\n' | '\t'))
        || matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{fe00}'..='\u{fe0e}'
            | '\u{feff}' | '\u{ffa0}' | '\u{e0000}'..='\u{e0fff}')
}

fn whole(text: &str) -> (String, bool) {
    let shown: String = redact_known_secrets(text)
        .chars()
        .filter(|c| !unseen(*c))
        .take(SHOWN_CHARS)
        .collect::<String>()
        .replace("```", "'''");
    let whole = shown == text;
    (shown, whole)
}

fn trust_window_text(window: &ChoiceWindow, trust: &str) -> String {
    let safe = |value: &str| {
        (!value.is_empty()
            && value.len() <= 128
            && value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b':'))
            && whole(value).1)
            .then(|| format!("`{value}`"))
    };
    let node = safe(&window.owner.owner_node).unwrap_or_else(|| "AgentDesk가 도는 컴퓨터".into());
    let session = safe(&window.owner.logical_key).unwrap_or_else(|| "이 채널의 Claude".into());
    let open = window
        .location
        .as_ref()
        .and_then(|at| {
            let route = window
                .owner
                .channel_id
                .parse()
                .ok()
                .and_then(crate::services::session_host::thread_host::reattach_route)?;
            (at.execution_node == window.owner.owner_node
                && at.is_at(
                    route.endpoint.location_fields(),
                    &route.endpoint.session_name,
                ))
            .then_some(())?;
            if let Some(cmd) = crate::services::session_host::registry::attach_command(at) {
                return Some(format!("같은 엔진 서버에 연결된 터미널에서 `{cmd}`로 열고"));
            }
            let engine = route.endpoint.host.label();
            let ids = at
                .pane_id
                .splitn(2, '|')
                .map(safe)
                .collect::<Option<Vec<_>>>()?;
            Some(format!(
                "같은 {engine} 서버의 터미널 목록에서 {}을 찾아 열고",
                ids.join(" / ")
            ))
        })
        .unwrap_or_else(|| "터미널 목록에서 열고".into());
    format!(
        "폴더 신뢰 확인에서 멈췄어요. {node}에서 {session} 세션을 {open} 창에 표시된 폴더를 본 뒤 직접 답해 주세요. {trust}"
    )
}

fn describe(window: &ChoiceWindow, project: bool) -> Option<Prompt> {
    use BlockedKind::*;
    let record = &window.record;
    let claude = window.owner.provider == "claude";
    let kind = match record.kind {
        _ if !claude && !project => return None,
        Some(Question) => "질문",
        Some(Permission) => "권한 요청",
        _ if !project => return None,
        Some(Auth) => "로그인 요청",
        None => "확인 요청",
    };
    let provider = if claude { "Claude" } else { "Codex" };
    let trust = "이 폴더를 신뢰할지 확인해 주세요.";
    let mut prompt = Prompt {
        title: format!("{provider} {kind}"),
        waiting: project.then(|| {
            let msg = whole(record.message()).0;
            let tool = msg.strip_prefix("approve ").and_then(|s| s.split_once(':'));
            let msg = match (record.kind, msg.as_str(), tool) {
                (Some(Permission), "trust this folder", _) => trust.into(),
                (Some(Permission), _, Some((name, _))) => {
                    format!("{name} 사용을 허용할지 확인해 주세요.")
                }
                _ => msg,
            };
            format!(
                "{kind} · {msg} 터미널 목록에서 이 스레드의 {provider} 세션을 열어 답해 주세요."
            )
        }),
        text: if claude
            && !project
            && record.kind == Some(Permission)
            && record.message() == "trust this folder"
        {
            trust_window_text(window, trust)
        } else {
            "터미널에서 답해 주세요. 어떤 요청인지 확인되면 여기에 버튼이 생겨요.".into()
        },
        note: None,
        request: None,
        reported_at: window.record.reported_at,
        kept: None,
        choices: Vec::new(),
    };
    let Some((seq, id, asked, agent)) =
        choice_request(&window.nonce, |asked| asked_in(window, asked))
    else {
        return Some(prompt);
    };
    if let Some(agent) = agent {
        let who = format!("Claude의 서브에이전트 {}", collapsed(&whole(&agent).0));
        prompt.title = format!("{} · {kind}", who.trim_end());
    }
    let kept = keep_choice_request(&window.nonce, &id);
    prompt.request = Some((seq, id));
    match asked {
        ChoiceRequest::Permission(tool, target) => {
            let text = match tool.as_str() {
                "WebFetch" => "주소 비공개",
                name if name.starts_with("mcp__") => "입력 비공개",
                _ => &target,
            };
            let (name, _) = whole(&tool);
            let (shown, whole) = whole(text);
            prompt.kept = kept.filter(|_| whole && text == target);
            prompt.text = format!("{name}\n```\n{shown}\n```");
            if whole && tool == "Bash" {
                prompt.choices.push(Answer::AllowOnce);
            } else {
                prompt.note = Some("요청이 다 보이지 않아 거절만 누를 수 있어요.".into());
            }
            prompt.choices.push(Answer::Deny);
        }
        ChoiceRequest::Question { title, options } => {
            let lines = options.iter().enumerate().map(|(at, (label, about))| {
                let dash = if about.is_empty() { "" } else { " — " };
                format!("{}. {label}{dash}{about}", at + 1)
            });
            let text = format!("{title}\n\n{}", lines.collect::<Vec<_>>().join("\n"));
            let (shown, whole) = whole(&text);
            prompt.text = shown;
            if whole {
                prompt.kept = kept;
                prompt.choices = options
                    .into_iter()
                    .enumerate()
                    .map(|(at, (label, _))| Answer::Option(at + 1, label))
                    .collect();
            } else {
                prompt.note = Some("질문이 다 보이지 않아 터미널에서만 답할 수 있어요.".into());
            }
        }
    }
    Some(prompt)
}

impl Card {
    fn body(&self) -> Result<Value, Error> {
        let text = |id: &str, text: &str| json!({"id":id,"component":"Text","text":text});
        let mut children = vec![json!("text")];
        let body = match (&self.prompt.waiting, &self.prompt.request) {
            (Some(why), Some(_)) => format!("{why}\n{}", self.prompt.text),
            (Some(why), None) => why.clone(),
            _ => self.prompt.text.clone(),
        };
        let mut nodes = vec![text("text", &body)];
        let line = if self.message == 0 && !self.prompt.choices.is_empty() {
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
                    Answer::AllowOnce => ("이번 한 번 허용".to_owned(), "success"),
                    Answer::Deny => ("거절".to_owned(), "danger"),
                    Answer::Option(number, label) => {
                        let label = format!("{number}. {label}");
                        (label.chars().take(40).collect(), "primary")
                    }
                };
                nodes.push(text(&format!("label{index}"), &label));
                nodes.push(
                    json!({"id":index.to_string(),"component":"Button","variant":style,
                    "child":format!("label{index}"),"action":{"event":{"name":"choice"}}}),
                );
                buttons.push(json!(index.to_string()));
            }
            children.push(json!(format!("row{row}")));
            nodes.push(json!({"id":format!("row{row}"),"component":"Row","children":buttons}));
        }
        nodes.push(
            json!({"id":"root","component":"Card","title":self.prompt.title,"children":children}),
        );
        let surface = Surface::publication(&json!({"version":"1.0","createSurface":{
            "surfaceId":"session-choice","catalogId":OPENUI,"components":nodes}}))?;
        let opened = self.opened.simple();
        let id = |index: &str| format!("{PREFIX}{}:{opened}:{}:{index}", self.nonce, self.revision);
        let closed = self.message == 0 || self.state != State::Open;
        let phase = if closed { Phase::Disabled } else { Phase::Live };
        Ok(json!(surface.render_as(id, phase)?.message))
    }

    fn shows(&self, boot: Uuid, window: &ChoiceWindow, prompt: &Prompt) -> bool {
        self.boot == boot
            && self.opened == window.opened
            && self.nonce == window.nonce
            && (self.prompt.request.is_none()
                || prompt.request.is_none()
                || self.prompt.request == prompt.request)
    }
}

#[derive(Clone)]
struct Row {
    raw: String,
    card: Card,
}

impl Row {
    async fn load(pool: &PgPool, nonce: &str) -> Result<Option<Self>, Error> {
        let raw = sqlx::query_scalar::<_, String>("SELECT value FROM kv_meta WHERE key=$1")
            .bind(format!("{KEY}{nonce}"))
            .fetch_optional(pool)
            .await?;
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
        let done = sqlx::query(
            "WITH won AS (UPDATE kv_meta SET value=$3 WHERE key=$1 AND value=$2 RETURNING 1)
            SELECT pg_notify('adk_session_choice','')::text FROM won",
        )
        .bind(format!("{KEY}{}", self.card.nonce))
        .bind(&self.raw)
        .bind(&raw)
        .fetch_optional(pool)
        .await?;
        if done.is_some() {
            *self = Self { raw, card };
        }
        Ok(done.is_some())
    }

    async fn settle(&mut self, pool: &PgPool, http: &Http) -> Result<bool, Error> {
        let card = &self.card;
        if card.shown < card.revision {
            let (channel, message) = (ChannelId::new(card.channel), MessageId::new(card.message));
            match dispatch_channel_edit(http, channel, message, card.body()?).await {
                Ok(_) => {}
                Err(error) if super::http::is_missing_message_or_channel(&error) => {}
                Err(error) => return Err(error.into()),
            }
            if !self.change(pool, |card| card.shown = card.revision).await? {
                return Ok(false);
            }
        }
        if self.card.state != State::Closed {
            return Ok(false);
        }
        let done = sqlx::query("DELETE FROM kv_meta WHERE key=$1 AND value=$2")
            .bind(format!("{KEY}{}", self.card.nonce))
            .bind(&self.raw)
            .execute(pool)
            .await?;
        Ok(done.rows_affected() == 1)
    }
}

async fn enabled(http: &Arc<Http>, channel: ChannelId) -> Result<bool, Error> {
    if channel_has_agent_binding(channel, None) {
        return Ok(true);
    }
    let parent = match session_runtime::known_thread_parent(channel) {
        Some(parent) => Some(parent.into()),
        None => session_runtime::checked_thread_parent(http, channel).await?,
    };
    Ok(parent.is_some_and(|parent| channel_has_agent_binding(parent, None)))
}

pub(super) async fn click(
    pool: &PgPool,
    http: &Arc<Http>,
    i: &ComponentInteraction,
    provider: &ProviderKind,
) -> Result<bool, Error> {
    let fields: Vec<_> = i.data.custom_id.split(':').collect();
    let ["sc", nonce, opened, revision, index] = fields.as_slice() else {
        return Ok(false);
    };
    let (Ok(opened), Ok(revision), Ok(index)) = (
        opened.parse::<Uuid>(),
        revision.parse::<u64>(),
        index.parse::<usize>(),
    ) else {
        return Ok(false);
    };
    if i.user.bot || i.guild_id.is_none() {
        return Ok(false);
    }
    let Some(mut row) = Row::load(pool, nonce).await? else {
        return Ok(false);
    };
    let card = &row.card;
    let current = card.state == State::Open
        && card.opened == opened
        && card.revision == revision
        && card.shown == revision
        && card.channel == i.channel_id.get()
        && card.message == i.message.id.get()
        && card.provider == provider.as_str()
        && index < card.prompt.choices.len();
    if !current || !enabled(http, i.channel_id).await? {
        return Ok(false);
    }
    row.change(pool, |card| {
        card.state = State::Clicked;
        card.picked = Some((index, i.user.id.get()));
    })
    .await
}

pub(super) async fn component(
    ctx: &Context,
    i: &ComponentInteraction,
    data: &Data,
) -> Result<bool, Error> {
    if !i.data.custom_id.starts_with(PREFIX) {
        return Ok(false);
    }
    i.defer_ephemeral(ctx).await?;
    let taken = match &data.shared.pg_pool {
        Some(pool) => click(pool, &ctx.http, i, &data.provider).await,
        None => Err("postgres unavailable".into()),
    };
    let answer = match taken {
        Ok(true) => "선택을 받았어요. 결과는 카드에 표시할게요.",
        Ok(false) => "이미 답했거나 닫힌 선택이에요.",
        Err(error) => {
            tracing::warn!(%error, "session choice click unconfirmed");
            "선택을 받았는지 확인하지 못했어요. 카드를 확인해 주세요."
        }
    };
    i.edit_response(ctx, text_reply::edit().content(answer))
        .await?;
    Ok(true)
}

#[derive(Debug, PartialEq, Eq)]
enum Sent {
    Busy,
    Unread,
    Changed,
    Refused,
    Confirmed(String),
    Elsewhere,
    Delivered { released: bool },
    DeliveryUnknown,
}

fn send(
    window: &ChoiceWindow,
    card: &Card,
    at: usize,
    owner: impl FnOnce() -> Option<HostedExecution>,
    claim: impl FnOnce() -> bool,
) -> Sent {
    let (Some((seq, id)), Some(choice)) = (&card.prompt.request, card.prompt.choices.get(at))
    else {
        return Sent::Changed;
    };
    let waiting = HostStatusObservation::Reported(window.record.clone());
    let pressed = try_with_composer_mutation_lock(&window.owner.logical_key, || {
        let execution = owner().ok_or(Sent::Unread)?;
        if execution.execution_nonce != window.nonce || execution.owner != window.owner {
            return Err(Sent::Changed);
        }
        let core = CoreExecution::of(&execution).ok_or(Sent::Changed)?;
        let key = choice.key().ok_or(Sent::Changed)?;
        let seen = core.host().observe_status(core.session());
        if matches!(seen, HostStatusObservation::Unavailable(_)) {
            return Err(Sent::Unread);
        }
        if seen != waiting || !claim() {
            return Err(Sent::Changed);
        }
        let current = || {
            let windows = CHOICE_WINDOWS.borrow();
            windows.get(&card.channel).and_then(Option::as_ref) == Some(window)
                && choice_request(&window.nonce, |asked| asked_in(window, asked))
                    .map(|(seq, id, ..)| (seq, id))
                    == card.prompt.request
        };
        match core.press_in(window.record.clone(), key, current) {
            None => Err(Sent::Changed),
            Some(Ok(HostMutation::Refused(_))) => Err(Sent::Refused),
            Some(sent) => Ok((core, sent == Ok(HostMutation::Confirmed))),
        }
    });
    let (core, delivered) = match pressed.unwrap_or(Err(Sent::Busy)) {
        Ok(sent) => sent,
        Err(unsent) => return unsent,
    };
    let deadline = std::time::Instant::now() + CONFIRM_WITHIN;
    let mut released = false;
    loop {
        if !released {
            let seen = core.host().observe_status(core.session());
            use HostStatusObservation::{Exited, Reported};
            released = seen != waiting && matches!(seen, Reported(_) | Exited);
        }
        if released && let Some(answer) = choice_answer(&window.nonce, *seq, id) {
            match choice {
                Answer::AllowOnce => return Sent::Confirmed("이번 한 번 허용했어요.".into()),
                Answer::Deny => return Sent::Elsewhere,
                Answer::Option(number, label) if answer.as_str() == Some(label.as_str()) => {
                    return Sent::Confirmed(format!("{number}. {label}"));
                }
                Answer::Option(..) if answer.is_string() => return Sent::Elsewhere,
                _ => {}
            }
        }
        if std::time::Instant::now() >= deadline {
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
    posting: Option<String>,
    done: Option<(Uuid, Option<u64>)>,
    boot: Uuid,
    started: Instant,
}

impl Worker {
    fn seen(&self) -> Option<Option<ChoiceWindow>> {
        let windows = CHOICE_WINDOWS.borrow();
        let window = windows.get(&self.channel)?;
        let ours = |window: &ChoiceWindow| window.belongs(&self.shared, &self.provider);
        window.as_ref().is_none_or(ours).then(|| window.clone())
    }

    async fn step(&mut self) -> Result<Option<Duration>, Error> {
        let seen = self.seen();
        let window = seen.clone().flatten();
        let nonce = self.nonce.as_ref().or(window.as_ref().map(|w| &w.nonce));
        let Some(nonce) = nonce else { return Ok(None) };
        if let Some(raw) = &self.posting {
            sqlx::query("INSERT INTO kv_meta(key,value) VALUES($1,$2) ON CONFLICT DO NOTHING")
                .bind(format!("{KEY}{nonce}"))
                .bind(raw)
                .execute(&self.pool)
                .await?;
            self.posting = None;
        }
        let mut row = Row::load(&self.pool, nonce).await?;
        let project = window.is_some() && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM stage_runs WHERE state <> 'settled' AND revoked_at IS NULL AND evidence->>'thread_id' = $1)"
        ).bind(self.channel.to_string()).fetch_one(&self.pool).await?;
        if self.seen() != seen {
            return Ok(Some(Duration::ZERO));
        }
        if let Some(row) = &mut row
            && row.card.boot != self.boot
            && matches!(row.card.state, State::Open | State::Clicked)
        {
            if seen.is_none() && self.started.elapsed() < SEEN_AGAIN_WITHIN {
                return Ok(Some(RETRY));
            }
            if let Some(window) = &window {
                self.resume(row, window).await?;
            }
        }
        let prompt = window.as_ref().and_then(|w| describe(w, project));
        let now = window.zip(prompt);
        let http = self.shared.serenity_http_or_token_fallback();
        let http = http.ok_or("discord client unavailable")?;
        if let Some(mut row) = row {
            self.nonce = Some(row.card.nonce.clone());
            let wait = self.advance(&mut row, now.as_ref()).await?;
            if !row.settle(&self.pool, &http).await? {
                return Ok(Some(wait));
            }
        }
        self.nonce = None;
        let Some((window, prompt)) = now else {
            return Ok(seen.flatten().map(|_| pg_wakeup::FALLBACK));
        };
        if self.seen().flatten().as_ref() != Some(&window) {
            return Ok(Some(Duration::ZERO));
        }
        let answered = self.done.is_some_and(|(opened, request)| {
            opened == window.opened
                && (prompt.request.is_none() || prompt.request.as_ref().map(|r| r.0) == request)
        });
        if !answered && enabled(&http, self.channel.into()).await? {
            self.post(&http, window, prompt).await?;
            return Ok(Some(Duration::ZERO));
        }
        Ok(Some(pg_wakeup::FALLBACK))
    }

    async fn resume(&self, row: &mut Row, window: &ChoiceWindow) -> Result<(), Error> {
        let (card, at) = (&row.card, window.record.reported_at);
        let here = card.nonce == window.nonce && card.channel == self.channel;
        let project = card.prompt.waiting.is_some();
        let same = here && at.is_some() && card.prompt.reported_at == at;
        if let Some(kept) = card.prompt.kept.clone().filter(|_| same) {
            restore_choice_request(&window.nonce, kept);
        } else if !project || !here || card.prompt.request.is_some() {
            return Ok(());
        }
        let Some(mut prompt) = describe(window, project) else {
            return Ok(());
        };
        prompt.reported_at = card.prompt.reported_at;
        let request = std::mem::replace(&mut prompt.request, card.prompt.request.clone());
        if card.state == State::Open && prompt == card.prompt {
            row.change(&self.pool, |card| {
                (card.boot, card.opened) = (self.boot, window.opened);
                card.prompt.request = request;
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
    ) -> Result<(), Error> {
        let channel = ChannelId::new(self.channel);
        let guild = if prompt.waiting.is_some() {
            (self.shared.runtime_ports.channel)(&self.shared.http, channel)
                .await
                .ok()
                .flatten()
                .filter(|info| info.id == channel)
                .map(|info| info.guild_id)
        } else {
            None
        };
        if self.seen().flatten().as_ref() != Some(&window) {
            return Ok(());
        }
        let mut card = Card {
            boot: self.boot,
            node: local_node(),
            provider: self.provider.as_str().into(),
            bot: self.shared.token_hash.clone(),
            nonce: window.nonce,
            opened: window.opened,
            guild,
            channel: self.channel,
            message: 0,
            state: State::Open,
            revision: u64::from(!prompt.choices.is_empty()),
            shown: 0,
            picked: None,
            result: None,
            prompt,
        };
        let message = dispatch_channel_card(http, channel, &card.body()?).await?;
        card.guild = message.guild_id.map(|id| id.get()).or(guild);
        card.message = message.id.get();
        self.posting = Some(serde_json::to_string(&card)?);
        self.nonce = Some(card.nonce);
        Ok(())
    }

    async fn advance(
        &mut self,
        row: &mut Row,
        now: Option<&(ChoiceWindow, Prompt)>,
    ) -> Result<Duration, Error> {
        let same = now.filter(|(window, prompt)| row.card.shows(self.boot, window, prompt));
        let idle = pg_wakeup::FALLBACK;
        let Some((window, prompt)) = same else {
            if row.card.state != State::Closed {
                let ours = row.card.boot == self.boot;
                let seen = ours && CHOICE_WINDOWS.borrow().contains_key(&self.channel);
                let why = match (ours, seen, row.card.state) {
                    (false, ..) => RESTARTED,
                    (_, false, _) => "창을 더 확인할 수 없어 닫았어요. 터미널에서 답해 주세요.",
                    (.., State::Clicked) => MOVED,
                    _ => "카드를 누르기 전에 창이 닫혔어요. 터미널이나 일반 글로 답했을 수 있어요.",
                };
                self.finish(row, why.to_owned(), seen).await?;
            }
            return Ok(RETRY);
        };
        match row.card.state {
            State::Open if row.card.prompt != *prompt => {
                let prompt = prompt.clone();
                row.change(&self.pool, |card| {
                    (card.prompt, card.result) = (prompt, None);
                    card.revision += 1;
                })
                .await?;
                Ok(idle)
            }
            State::Clicked => self.answer(row, window).await,
            State::Sending => {
                self.finish(row, DELIVERY_UNKNOWN.into(), true).await?;
                Ok(RETRY)
            }
            State::Open | State::Closed => Ok(idle),
        }
    }

    async fn finish(&mut self, row: &mut Row, result: String, over: bool) -> Result<(), Error> {
        let closed = row
            .change(&self.pool, |card| {
                card.state = State::Closed;
                card.revision += 1;
                card.result = Some(result);
            })
            .await?;
        if closed && row.card.boot == self.boot {
            let request = row.card.prompt.request.as_ref();
            self.done = Some((row.card.opened, request.map(|r| r.0)));
            if over && let Some((seq, id)) = request {
                settle_choice_request(&row.card.nonce, *seq, id);
            }
        }
        Ok(())
    }

    async fn answer(&mut self, row: &mut Row, window: &ChoiceWindow) -> Result<Duration, Error> {
        let (at, user) = row.card.picked.ok_or("session choice lost its pick")?;
        let channel = ChannelId::new(self.channel);
        let (shared, provider) = (self.shared.clone(), self.provider.clone());
        let (pool, window) = (self.pool.clone(), window.clone());
        let mut claimed = row.clone();
        let runtime = tokio::runtime::Handle::current();
        let (sent, claimed) = tokio::task::spawn_blocking(move || {
            let card = claimed.card.clone();
            let owner = || runtime.block_on(admitted_execution(&shared, &provider, channel));
            let claim = || {
                let claim = claimed.change(&pool, |card| card.state = State::Sending);
                runtime.block_on(claim).unwrap_or(false)
            };
            let sent = send(&window, &card, at, owner, claim);
            (sent, claimed)
        })
        .await?;
        *row = claimed;
        let who = format!("<@{user}>");
        let result = match sent {
            Sent::Busy => return Ok(CONFIRM_EVERY),
            Sent::Unread => return Ok(RETRY),
            Sent::Refused => {
                row.change(&self.pool, |card| {
                    (card.state, card.picked) = (State::Open, None);
                    card.revision += 1;
                    card.result = Some("키를 보내지 못했어요. 다시 눌러 주세요.".into());
                })
                .await?;
                return Ok(pg_wakeup::FALLBACK);
            }
            Sent::Changed => MOVED.to_owned(),
            Sent::Confirmed(what) => format!("{who}: {what}"),
            Sent::Elsewhere => "다른 곳에서 먼저 답했어요.".to_owned(),
            Sent::DeliveryUnknown => DELIVERY_UNKNOWN.into(),
            Sent::Delivered { released: true } => {
                let choice = match &row.card.prompt.choices[at] {
                    Answer::Deny => "거절",
                    Answer::AllowOnce => "이번 한 번 허용",
                    Answer::Option(..) => "선택",
                };
                format!("{who}의 ‘{choice}’ 답을 보냈고 창이 닫혔어요. 결과를 확인하지 못했어요.")
            }
            Sent::Delivered { released: false } => {
                format!("{who}의 답을 보냈지만 결과를 확인하지 못했어요. 터미널을 확인해 주세요.")
            }
        };
        self.finish(row, result, true).await?;
        Ok(RETRY)
    }

    async fn run(mut self) {
        let mut windows = CHOICE_WINDOWS.subscribe();
        let mut requests = CHOICE_REQUESTS.subscribe();
        let mut clicks = pg_wakeup::subscribe(&self.pool, pg_wakeup::Topic::SessionChoice);
        loop {
            windows.borrow_and_update();
            requests.borrow_and_update();
            clicks.begin_read();
            let wait = match self.step().await {
                Ok(None) => return,
                Ok(Some(wait)) => wait,
                Err(error) => {
                    tracing::warn!(%error, channel_id = self.channel, "session choice deferred");
                    RETRY
                }
            };
            tokio::select! {
                _ = windows.changed() => {}
                _ = requests.changed() => {}
                () = clicks.changed() => {}
                () = tokio::time::sleep_until(Instant::now() + wait) => {}
            }
        }
    }
}

async fn stored_channels(
    shared: &SharedData,
    provider: &ProviderKind,
) -> Result<HashMap<u64, Option<String>>, Error> {
    let pool = shared.pg_pool.as_ref().ok_or("postgres unavailable")?;
    let rows =
        sqlx::query_scalar::<_, String>("SELECT value FROM kv_meta WHERE starts_with(key,$1)")
            .bind(KEY)
            .fetch_all(pool)
            .await?;
    let ours = |card: &Card| {
        card.bot == shared.token_hash
            && card.provider == provider.as_str()
            && card.node == local_node()
    };
    Ok(rows
        .iter()
        .filter_map(|raw| serde_json::from_str::<Card>(raw).ok())
        .filter(ours)
        .map(|card| (card.channel, Some(card.nonce)))
        .collect())
}

pub(super) async fn follow(shared: Weak<SharedData>, provider: ProviderKind) {
    let mut windows = CHOICE_WINDOWS.subscribe();
    let mut serving: HashMap<tokio::task::Id, u64> = HashMap::new();
    let mut workers = JoinSet::new();
    let boot = Uuid::new_v4();
    let mut pending = loop {
        let Some(data) = shared.upgrade() else { return };
        match stored_channels(&data, &provider).await {
            Ok(channels) => break channels,
            Err(error) => tracing::warn!(%error, "session choice recovery deferred"),
        }
        drop(data);
        tokio::time::sleep(pg_wakeup::FALLBACK).await;
    };
    loop {
        let Some(data) = shared.upgrade() else { return };
        let Some(pool) = &data.pg_pool else { return };
        for (&channel, window) in windows.borrow_and_update().iter() {
            if window
                .as_ref()
                .is_some_and(|window| window.belongs(&data, &provider))
            {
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
                started: Instant::now(),
            };
            serving.insert(workers.spawn(worker.run()).id(), channel);
        }
        drop(data);
        tokio::select! {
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
    if matches!(provider, ProviderKind::Claude | ProviderKind::Codex) && shared.pg_pool.is_some() {
        let follow = follow(Arc::downgrade(shared), provider.clone());
        super::task_supervisor::spawn_observed("session_choice", follow);
    }
}

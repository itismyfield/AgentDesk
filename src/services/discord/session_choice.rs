use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Weak};
use std::time::Duration;

use adk_discord::services::discord::a2ui::{OPENUI, Surface};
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
use crate::config::session_hosts::boot::local_node;
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::services::channel_roles::config_projection::channel_a2ui_enabled;
use crate::services::claude_tui::composer_lock::try_with_composer_mutation_lock;
use crate::services::claude_tui::hook_server::{
    CHOICE_REQUESTS, ChoiceRequest, choice_answer, choice_request, settle_choice_request,
};
use crate::services::provider::ProviderKind;
use crate::services::session_host::model::{BlockedKind, Osc7501State};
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

const RESTARTED: &str = "서버가 다시 시작돼 닫았어요. 창이 남아 있으면 새 카드를 올려요.";
const MOVED: &str = "누른 답을 보내기 전에 창이 바뀌어 보내지 않았어요.";

static BOOT: LazyLock<Uuid> = LazyLock::new(Uuid::new_v4);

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
enum Answer {
    AllowOnce,
    Deny,
    Option(usize),
}

impl Answer {
    fn key(self) -> Option<HostKey> {
        match self {
            Self::AllowOnce => HostKey::digit(1),
            Self::Deny => Some(HostKey::Escape),
            Self::Option(number) => HostKey::digit(number),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Choice {
    answer: Answer,
    label: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Prompt {
    title: String,
    text: String,
    note: Option<String>,
    request: Option<u64>,
    tool_use: Option<String>,
    choices: Vec<Choice>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Card {
    boot: Uuid,
    node: Option<String>,
    provider: String,
    bot: String,
    nonce: String,
    opened: Uuid,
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

fn single_question(input: &Value) -> Option<(&str, Vec<&str>)> {
    let [question] = input["questions"].as_array()?.as_slice() else {
        return None;
    };
    if question["multiSelect"] == true {
        return None;
    }
    let options = question["options"].as_array()?;
    let labels: Option<Vec<_>> = options.iter().map(|it| it["label"].as_str()).collect();
    let labels = labels.filter(|labels| (1..=9).contains(&labels.len()))?;
    Some((question["question"].as_str()?, labels))
}

fn asked_in(window: &ChoiceWindow, asked: &ChoiceRequest) -> bool {
    let question = asked.tool == "AskUserQuestion";
    if window.record.kind == Some(BlockedKind::Question) {
        return question
            && single_question(&asked.input).is_some_and(|(title, labels)| {
                let text = format!("answer: {title} ({})", labels.join(" · "));
                window.record.says(&collapsed(&text))
            });
    }
    let name = match asked.tool.as_str() {
        "Edit" => "Update",
        tool => tool,
    };
    let values = asked.input.as_object().into_iter().flatten();
    !question
        && values.filter_map(|(_, value)| value.as_str()).any(|text| {
            window
                .record
                .says(&format!("approve {name}: {}", collapsed(text)))
                || (text.chars().count() > SHOWN_CHARS && window.record.says(LONG_PROMPT))
        })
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

fn describe(window: &ChoiceWindow) -> Prompt {
    let question = window.record.kind == Some(BlockedKind::Question);
    let title = match question {
        true => "Claude가 질문했어요",
        false => "Claude가 권한을 요청했어요",
    };
    let mut prompt = Prompt {
        title: title.into(),
        text: "터미널에서 답해 주세요. 어떤 요청인지 확인되면 여기에 버튼이 생겨요.".into(),
        note: None,
        request: None,
        tool_use: None,
        choices: Vec::new(),
    };
    let Some(asked) = choice_request(&window.nonce, |asked| asked_in(window, asked)) else {
        return prompt;
    };
    (prompt.request, prompt.tool_use) = (Some(asked.seq), asked.id.clone());
    if question {
        let Some((title, labels)) = single_question(&asked.input) else {
            return prompt;
        };
        let options = &asked.input["questions"][0]["options"];
        let lines = labels.iter().enumerate().map(|(at, label)| {
            let about = options[at]["description"].as_str().unwrap_or_default();
            let dash = if about.is_empty() { "" } else { " — " };
            format!("{}. {label}{dash}{about}", at + 1)
        });
        let text = format!("{title}\n\n{}", lines.collect::<Vec<_>>().join("\n"));
        let (shown, whole) = whole(&text);
        prompt.text = shown;
        if !whole {
            prompt.note = Some("질문이 다 보이지 않아 터미널에서만 답할 수 있어요.".into());
            return prompt;
        }
        let choice = |(at, label): (usize, &&str)| Choice {
            answer: Answer::Option(at + 1),
            label: (*label).to_owned(),
        };
        prompt.choices = labels.iter().enumerate().map(choice).collect();
        return prompt;
    }
    let body = match (asked.tool.as_str(), asked.input["command"].as_str()) {
        ("Bash", Some(command)) => command.to_owned(),
        _ => serde_json::to_string_pretty(&asked.input).unwrap_or_default(),
    };
    let (shown, whole) = whole(&body);
    prompt.text = format!("{}\n```\n{shown}\n```", asked.tool);
    if whole {
        prompt.choices.push(Choice {
            answer: Answer::AllowOnce,
            label: "이번 한 번 허용".into(),
        });
    } else {
        prompt.note = Some("요청이 다 보이지 않아 거절만 누를 수 있어요.".into());
    }
    prompt.choices.push(Choice {
        answer: Answer::Deny,
        label: "거절".into(),
    });
    prompt
}

impl Card {
    fn body(&self) -> Result<Value, Error> {
        let text = |id: &str, text: &str| json!({"id":id,"component":"Text","text":text});
        let mut children = vec![json!("text")];
        let mut nodes = vec![text("text", &self.prompt.text)];
        if let Some(line) = self.result.as_ref().or(self.prompt.note.as_ref()) {
            children.push(json!("line"));
            nodes.push(text("line", line));
        }
        for (row, choices) in self.prompt.choices.chunks(5).enumerate() {
            let mut buttons = Vec::new();
            for (at, choice) in choices.iter().enumerate() {
                let index = row * 5 + at;
                let (label, style) = match choice.answer {
                    Answer::AllowOnce => (choice.label.clone(), "success"),
                    Answer::Deny => (choice.label.clone(), "danger"),
                    Answer::Option(number) => {
                        let label = format!("{number}. {}", choice.label);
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
        let id = |index: &str| {
            format!(
                "{PREFIX}{}:{}:{}:{index}",
                self.nonce,
                self.opened.simple(),
                self.revision
            )
        };
        let closed = self.state != State::Open;
        Ok(json!(surface.render_as(id, closed)?.message))
    }

    fn shows(&self, window: &ChoiceWindow, prompt: &Prompt) -> bool {
        self.boot == *BOOT
            && self.opened == window.opened
            && self.nonce == window.nonce
            && !self
                .prompt
                .request
                .is_some_and(|known| prompt.request.is_some_and(|request| request != known))
    }
}

#[derive(Clone)]
struct Row {
    raw: String,
    card: Card,
}

impl Row {
    fn of(card: Card) -> Result<Self, Error> {
        let raw = serde_json::to_string(&card)?;
        Ok(Self { raw, card })
    }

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

    async fn insert(&self, pool: &PgPool) -> Result<bool, Error> {
        let done =
            sqlx::query("INSERT INTO kv_meta(key,value) VALUES($1,$2) ON CONFLICT DO NOTHING")
                .bind(format!("{KEY}{}", self.card.nonce))
                .bind(&self.raw)
                .execute(pool)
                .await?;
        Ok(done.rows_affected() == 1)
    }

    async fn change(
        &mut self,
        pool: &PgPool,
        change: impl FnOnce(&mut Card),
    ) -> Result<bool, Error> {
        let mut card = self.card.clone();
        change(&mut card);
        let next = Self::of(card)?;
        let done = sqlx::query(
            "WITH won AS (UPDATE kv_meta SET value=$3 WHERE key=$1 AND value=$2 RETURNING 1)
            SELECT pg_notify('adk_session_choice','')::text FROM won",
        )
        .bind(format!("{KEY}{}", self.card.nonce))
        .bind(&self.raw)
        .bind(&next.raw)
        .fetch_optional(pool)
        .await?;
        if done.is_some() {
            *self = next;
        }
        Ok(done.is_some())
    }

    async fn close(&mut self, pool: &PgPool, result: String) -> Result<bool, Error> {
        self.change(pool, |card| {
            card.state = State::Closed;
            card.revision += 1;
            card.result = Some(result);
        })
        .await
    }

    async fn paint(&mut self, pool: &PgPool, http: &Http) -> Result<(), Error> {
        let card = &self.card;
        if card.shown < card.revision {
            let (channel, message) = (ChannelId::new(card.channel), MessageId::new(card.message));
            match dispatch_channel_edit(http, channel, message, card.body()?).await {
                Ok(_) => {}
                Err(error) if matches!(super::decision_forums::status(&error), Some(403 | 404)) => {
                }
                Err(error) => return Err(error.into()),
            }
            self.change(pool, |card| card.shown = card.revision).await?;
        }
        Ok(())
    }

    async fn settle(&self, pool: &PgPool) -> Result<bool, Error> {
        if self.card.state != State::Closed || self.card.shown < self.card.revision {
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
    if channel_a2ui_enabled(channel, None) {
        return Ok(true);
    }
    let parent = match session_runtime::known_thread_parent(channel) {
        Some(parent) => Some(parent.into()),
        None => session_runtime::checked_thread_parent(http, channel).await?,
    };
    Ok(parent.is_some_and(|parent| channel_a2ui_enabled(parent, None)))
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
    Confirmed,
    Elsewhere,
    Unconfirmed,
}

fn still_open(window: &ChoiceWindow, channel: u64, request: Option<u64>) -> bool {
    let windows = CHOICE_WINDOWS.borrow();
    let current = windows.get(&channel).and_then(Option::as_ref);
    current == Some(window) && describe(window).request == request
}

fn send(
    execution: &HostedExecution,
    window: &ChoiceWindow,
    card: &Card,
    choice: &Choice,
    claim: impl FnOnce() -> bool,
) -> Sent {
    let (Some(core), Some(key)) = (CoreExecution::of(execution), choice.answer.key()) else {
        return Sent::Changed;
    };
    let status = || core.host().observe_status(core.session());
    let waiting = HostStatusObservation::Reported(window.record);
    let pressed = try_with_composer_mutation_lock(&window.owner.logical_key, || {
        let seen = status();
        if matches!(seen, HostStatusObservation::Unavailable(_)) {
            return Err(Sent::Unread);
        }
        let current = seen == waiting && still_open(window, card.channel, card.prompt.request);
        if !current || !claim() {
            return Err(Sent::Changed);
        }
        Ok(core.press(&[key]))
    });
    match pressed {
        None => return Sent::Busy,
        Some(Err(unsent)) => return unsent,
        Some(Ok(Ok(HostMutation::Refused(why)))) => {
            tracing::warn!(
                ?why,
                channel_id = card.channel,
                "session choice key refused"
            );
            return Sent::Refused;
        }
        Some(Ok(_)) => {}
    }
    let deadline = std::time::Instant::now() + CONFIRM_WITHIN;
    let mut released = false;
    loop {
        let seen = status();
        released |= seen != waiting && !matches!(seen, HostStatusObservation::Unavailable(_));
        if released && let Some(sent) = outcome(window, card, choice, seen) {
            return sent;
        }
        if std::time::Instant::now() >= deadline {
            return Sent::Unconfirmed;
        }
        std::thread::sleep(CONFIRM_EVERY);
    }
}

fn outcome(
    window: &ChoiceWindow,
    card: &Card,
    choice: &Choice,
    seen: HostStatusObservation,
) -> Option<Sent> {
    let answered = card.prompt.tool_use.as_ref();
    let answered = answered.and_then(|id| choice_answer(&window.nonce, id));
    let working = matches!(seen, HostStatusObservation::Reported(now)
        if now.state == Osc7501State::Working);
    match (choice.answer, card.prompt.tool_use.is_some(), answered) {
        (Answer::AllowOnce, true, None) => working.then_some(Sent::Confirmed),
        (Answer::Deny, _, None) => (!working).then_some(Sent::Confirmed),
        (Answer::AllowOnce, ..) | (Answer::Option(_), false, _) => Some(Sent::Confirmed),
        (Answer::Deny, _, Some(_)) => Some(Sent::Elsewhere),
        (Answer::Option(_), true, None) => None,
        (Answer::Option(_), true, Some(answers)) => {
            let mut answers = answers.as_object().into_iter().flatten();
            let same = answers.any(|(_, answer)| *answer == json!(choice.label));
            Some(if same {
                Sent::Confirmed
            } else {
                Sent::Elsewhere
            })
        }
    }
}

struct Worker {
    shared: Arc<SharedData>,
    pool: PgPool,
    provider: ProviderKind,
    channel: u64,
    row: Option<Row>,
    done: Option<(Uuid, Option<u64>)>,
}

enum Next {
    Finished,
    Wait(Duration),
}

impl Worker {
    fn window(&self) -> Option<ChoiceWindow> {
        let windows = CHOICE_WINDOWS.borrow();
        let window = windows.get(&self.channel)?.as_ref()?;
        window
            .belongs(&self.shared, &self.provider)
            .then(|| window.clone())
    }

    async fn step(&mut self) -> Result<Next, Error> {
        let window = self.window();
        let nonce = self.row.as_ref().map(|row| row.card.nonce.clone());
        if let Some(nonce) = nonce.or(window.as_ref().map(|window| window.nonce.clone())) {
            self.row = Row::load(&self.pool, &nonce).await?;
        }
        let now = window.map(|window| {
            let prompt = describe(&window);
            (window, prompt)
        });
        let http = self.shared.serenity_http_or_token_fallback();
        let http = http.ok_or("discord client unavailable")?;
        if let Some(mut row) = self.row.take() {
            let next = self.advance(&mut row, now.as_ref()).await;
            let painted = row.paint(&self.pool, &http).await;
            let settled = row.settle(&self.pool).await;
            if !matches!(settled, Ok(true)) {
                self.row = Some(row);
            }
            let wait = next?;
            painted?;
            if !settled? {
                return Ok(Next::Wait(wait));
            }
        }
        let Some((window, prompt)) = now else {
            return Ok(Next::Finished);
        };
        if self.window().as_ref() != Some(&window) {
            return Ok(Next::Wait(Duration::ZERO));
        }
        let answered = self.done.is_some_and(|(opened, request)| {
            opened == window.opened && (prompt.request.is_none() || prompt.request == request)
        });
        if !answered && enabled(&http, self.channel.into()).await? {
            self.post(&http, &window, prompt).await?;
        }
        Ok(Next::Wait(pg_wakeup::FALLBACK))
    }

    async fn post(
        &mut self,
        http: &Http,
        window: &ChoiceWindow,
        prompt: Prompt,
    ) -> Result<(), Error> {
        let mut card = Card {
            boot: *BOOT,
            node: local_node(),
            provider: self.provider.as_str().into(),
            bot: self.shared.token_hash.clone(),
            nonce: window.nonce.clone(),
            opened: window.opened,
            channel: self.channel,
            message: 0,
            state: State::Open,
            revision: 0,
            shown: 0,
            picked: None,
            result: None,
            prompt,
        };
        let channel = ChannelId::new(self.channel);
        let message = dispatch_channel_card(http, channel, &card.body()?).await?;
        card.message = message.id.get();
        let row = Row::of(card.clone())?;
        if !matches!(row.insert(&self.pool).await, Ok(true)) {
            self.done = Some((card.opened, card.prompt.request));
            (card.state, card.revision) = (State::Closed, 1);
            card.result = Some("이 카드는 저장하지 못해 닫았어요. 터미널에서 답해 주세요.".into());
            dispatch_channel_edit(http, channel, message.id, card.body()?).await?;
            return Err("session choice card not stored".into());
        }
        self.row = Some(row);
        Ok(())
    }

    async fn advance(
        &mut self,
        row: &mut Row,
        now: Option<&(ChoiceWindow, Prompt)>,
    ) -> Result<Duration, Error> {
        let same = now.filter(|(window, prompt)| row.card.shows(window, prompt));
        let idle = pg_wakeup::FALLBACK;
        let Some((window, prompt)) = same else {
            if row.card.state != State::Closed {
                let ours = row.card.boot == *BOOT;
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
                let why = "답을 보냈는지 확인하지 못했어요. 터미널을 확인해 주세요.";
                self.finish(row, why.into(), true).await?;
                Ok(RETRY)
            }
            State::Open | State::Closed => Ok(idle),
        }
    }

    async fn finish(&mut self, row: &mut Row, result: String, over: bool) -> Result<(), Error> {
        self.done = Some((row.card.opened, row.card.prompt.request));
        if row.close(&self.pool, result).await?
            && over
            && let Some(request) = row.card.prompt.request
        {
            settle_choice_request(&row.card.nonce, request);
        }
        Ok(())
    }

    async fn answer(&mut self, row: &mut Row, window: &ChoiceWindow) -> Result<Duration, Error> {
        let picked = row.card.picked;
        let picked = picked.and_then(|(at, user)| Some((row.card.prompt.choices.get(at)?, user)));
        let Some((choice, user)) = picked.map(|(choice, user)| (choice.clone(), user)) else {
            return Err("session choice lost its pick".into());
        };
        let channel = ChannelId::new(self.channel);
        let execution = admitted_execution(&self.shared, &self.provider, channel).await;
        let Some(execution) = execution else {
            return Ok(RETRY);
        };
        if execution.execution_nonce != window.nonce || execution.owner != window.owner {
            let why = "실행이 바뀌어 누른 답을 보내지 않았어요.";
            self.finish(row, why.into(), false).await?;
            return Ok(RETRY);
        }
        let (pool, window, pressed) = (self.pool.clone(), window.clone(), choice.clone());
        let mut claimed = row.clone();
        let runtime = tokio::runtime::Handle::current();
        let (sent, claimed) = tokio::task::spawn_blocking(move || {
            let card = claimed.card.clone();
            let claim = || {
                let claim = claimed.change(&pool, |card| card.state = State::Sending);
                runtime.block_on(claim).unwrap_or(false)
            };
            let sent = send(&execution, &window, &card, &pressed, claim);
            (sent, claimed)
        })
        .await?;
        *row = claimed;
        let who = format!("<@{user}>");
        let what = match choice.answer {
            Answer::AllowOnce => "이번 한 번 허용했어요.".to_owned(),
            Answer::Deny => "거절했어요. 진행 중이던 턴도 멈췄어요.".to_owned(),
            Answer::Option(number) => format!("{number}. {}", choice.label),
        };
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
            Sent::Confirmed => format!("{who}: {what}"),
            Sent::Elsewhere => "다른 곳에서 먼저 답했어요.".to_owned(),
            Sent::Unconfirmed => {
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
                Ok(Next::Finished) => return,
                Ok(Next::Wait(wait)) => wait,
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

async fn retire_earlier_boot(shared: &SharedData, provider: &ProviderKind) -> Result<(), Error> {
    let pool = shared.pg_pool.as_ref().ok_or("postgres unavailable")?;
    let http = shared.serenity_http_or_token_fallback();
    let http = http.ok_or("discord client unavailable")?;
    let rows =
        sqlx::query_scalar::<_, String>("SELECT value FROM kv_meta WHERE starts_with(key,$1)")
            .bind(KEY)
            .fetch_all(pool)
            .await?;
    let mut failed = None;
    for raw in rows {
        let Ok(card) = serde_json::from_str::<Card>(&raw) else {
            continue;
        };
        let ours = card.bot == shared.token_hash
            && card.provider == provider.as_str()
            && card.node == local_node();
        if !ours || card.boot == *BOOT {
            continue;
        }
        let mut row = Row { raw, card };
        let retired = async {
            if row.card.state != State::Closed {
                row.close(pool, RESTARTED.into()).await?;
            }
            row.paint(pool, &http).await?;
            row.settle(pool).await.map(drop)
        };
        if let Err(error) = retired.await {
            failed = Some(error);
        }
    }
    failed.map_or(Ok(()), Err)
}

pub(super) async fn follow(shared: Weak<SharedData>, provider: ProviderKind) {
    let mut windows = CHOICE_WINDOWS.subscribe();
    let mut serving: HashMap<tokio::task::Id, u64> = HashMap::new();
    let mut workers = JoinSet::new();
    let mut retired = false;
    loop {
        let open: Vec<u64> = {
            let Some(shared) = shared.upgrade() else {
                return;
            };
            if !retired {
                let done = retire_earlier_boot(&shared, &provider).await;
                retired = done
                    .inspect_err(|error| tracing::warn!(%error, "earlier choice cards remain"))
                    .is_ok();
            }
            let windows = windows.borrow_and_update();
            let ours = windows.iter().filter(|(_, window)| {
                let window = window.as_ref();
                window.is_some_and(|window| window.belongs(&shared, &provider))
            });
            ours.map(|(channel, _)| *channel).collect()
        };
        for channel in open {
            let Some(shared) = shared.upgrade() else {
                return;
            };
            let Some(pool) = shared.pg_pool.clone() else {
                return;
            };
            if serving.values().any(|known| *known == channel) {
                continue;
            }
            let provider = provider.clone();
            let worker = Worker {
                shared,
                pool,
                provider,
                channel,
                row: None,
                done: None,
            };
            serving.insert(workers.spawn(worker.run()).id(), channel);
        }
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
            () = tokio::time::sleep(pg_wakeup::FALLBACK), if !retired => {}
        }
    }
}

pub(super) fn spawn(shared: &Arc<SharedData>, provider: &ProviderKind) {
    if *provider == ProviderKind::Claude && shared.pg_pool.is_some() {
        let follow = follow(Arc::downgrade(shared), provider.clone());
        super::task_supervisor::spawn_observed("session_choice", follow);
    }
}

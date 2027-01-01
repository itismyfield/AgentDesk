use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::Duration;

use crate::domain::ids::{ChannelId, MessageId};
use crate::services::chat::a2ui::{Phase, Surface};
use crate::services::chat::watch::activity::choice_window::{
    CHOICE_WINDOWS, ChoiceWindow,
    QuestionInput::{Direct, Text},
    WindowQuestion, admitted_execution, channel_execution, is_trust_window_text, trust_window_text,
};
use adk_runtime::services::agy_acp::relay::launch::{recorded_channels, recorded_state_for};
use chrono::{SubsecRound, Utc};
use poise::serenity_prelude::{
    self as serenity_prelude, ActionRowComponent, ApplicationId, ComponentInteraction,
    ComponentInteractionDataKind as Kind, Context, GuildId, Http, Message, ModalInteraction, User,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::task::JoinSet;
use tokio::time::Instant;
use uuid::Uuid;

use super::decisions::publication::mention;
use super::http::{
    dispatch_channel_card, dispatch_channel_edit_as, dispatch_channel_files, is_archived_thread,
};
use super::questions::Refused;
use super::questions::accept::{
    Access, Ask, ClosedThread, NotAllowed, Place, Reply, WRITTEN_UNITS, place,
};
use super::questions::deliver::{Delivery, EXPIRED, MOVED, RETRY, deliver};
use super::questions::prompt::{
    ATTACHMENT_FAILED, Answer, INCOMPLETE, Prompt, describe, permission_prompt, permission_window,
    tool_permission, tool_question,
};
use super::questions::record::{
    Card, DELIVERY_UNKNOWN, Ended, FIELD, Home, Row, Screen, State, WRITE, WRITTEN,
};
use super::{Data, Error, SharedData, formatting::text_reply, pg_wakeup};
use crate::config::session_hosts::local_node;
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::db::postgres::shared_config;
use crate::db::projects::runs::active_project_thread;
use crate::domain::provider::ProviderKind;
use crate::services::chat::input::{
    reserve_headless_turn, start::provider_dispatch::owner_admit_start,
};
use crate::services::chat::queue::input_owner::{ingress::Intake, start::HeadlessProvenance};
use crate::services::claude_tui::hook_server::{
    self, CHOICE_REQUESTS, ChoiceRequest, restore_choice_request, restore_question,
    settle_choice_request,
};
use crate::services::session_host::model::BlockedKind;
use crate::services::session_host::registry::CoreExecution;

const COMMAND: &str = "command.txt";
const PREFIX: &str = "sc:";
const TAKEN: &str = "이미 답했거나 닫힌 선택이에요.";
const SENDING: &str = "답을 전달하는 중이에요. 결과는 카드에 표시할게요.";
const NEXT_QUESTION: &str = "답을 골랐어요. 카드에서 다음 질문에 답해 주세요.";
const RESUME_REFUSED: &str = "권한 요청에 10분 동안 답이 없어 거절됐어요. 거절된 일은 다시 요청하거나 돌려서 하지 말고, 허락이 필요 없는 다른 방법으로 남은 일을 이어 가세요. 못 한 것은 답에 적으세요.";
const SEEN_AGAIN_WITHIN: Duration = Duration::from_secs(30);

const DISCONNECTED: &str = "카드 대기가 끝났어요. 창이 남아 있으면 터미널에서 답해 주세요.";
const CODEX_UNANSWERED: &str =
    "Codex가 답을 받지 못하고 끝나 실행하지 않았어요. 필요하면 다시 요청해 주세요.";
const RESTARTED: &str = "서버가 다시 시작돼 닫았어요. 창이 남아 있으면 새 카드를 올려요.";

impl SharedData {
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
    fn body(&self) -> Result<Value, Error> {
        let surface = Surface::publication(&self.surface(Screen::Channel))?;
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
        if let Some(owner) = self.notified {
            body["components"][0]["components"]
                .as_array_mut()
                .ok_or("missing card")?
                .insert(
                    0,
                    json!({"type":10,"content":mention(Some(owner.into())).trim_end()}),
                );
            if self.message == 0 {
                body["allowed_mentions"]["users"] = json!([owner.to_string()]);
            }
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
}

impl Row {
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
    match row.admit(access, ask).await {
        Ok(index) => Ok(Some((row, index))),
        Err(Refused::Unavailable(error)) if error.is::<NotAllowed>() => Err(error),
        _ => Ok(None),
    }
}

fn taken(answer: Result<bool, Refused>, more: bool) -> Result<Option<&'static str>, Error> {
    let next = if more { NEXT_QUESTION } else { SENDING };
    match answer {
        Err(Refused::Unavailable(error)) => Err(error),
        answer => Ok(answer.unwrap_or(false).then_some(next)),
    }
}

pub(super) async fn click(
    pool: &PgPool,
    access: Option<Access>,
    i: &ComponentInteraction,
    provider: &ProviderKind,
) -> Result<Option<&'static str>, Error> {
    let Some(access) = access else {
        return Ok(None);
    };
    let Some((mut row, index)) = pressed(pool, &access, i.into(), provider).await? else {
        return Ok(None);
    };
    let card = &row.card;
    let channel = super::ids::channel_id(i.channel_id);
    if card.prompt.choices[index] == Answer::AllowOnce && matches!(&i.data.kind, Kind::Button) {
        let http = super::outbound::bot_http::owner_bot(&access.shared.http)?;
        let message =
            super::http::channel_message_value(&http, channel, MessageId::new(card.message)).await;
        if !message.is_ok_and(|m| card.delivered(&m).unwrap_or(false)) {
            row.change(pool, Card::incomplete).await?;
            return Ok(None);
        }
    }
    let more = card.prompt.next.is_some();
    let reply = match &i.data.kind {
        Kind::Button => Reply::Button,
        Kind::StringSelect { values } => Reply::Picked(values.clone()),
        _ => return Ok(None),
    };
    let person = (index, i.user.id.get());
    taken(row.take(pool, person, reply, None).await, more)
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
                let content = receipt(failed.map(|_| None));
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
            click(
                pool,
                data.shared
                    .choice_access(crate::services::chat::ids::channel_id(i.channel_id)),
                i,
                &data.provider,
            )
            .await
        }
        Some(_) => Ok(None),
        None => Err("postgres unavailable".into()),
    };
    i.edit_response(ctx, text_reply::edit().content(receipt(taken)))
        .await?;
    Ok(true)
}

pub(super) fn receipt(taken: Result<Option<&'static str>, Error>) -> &'static str {
    match taken {
        Ok(taken) => taken.unwrap_or(TAKEN),
        Err(error) if error.is::<NotAllowed>() => "이 봇을 사용할 권한이 없어요.",
        Err(error) => {
            tracing::warn!(%error, "session choice click unconfirmed");
            "선택을 받았는지 확인하지 못했어요. 카드를 확인해 주세요."
        }
    }
}

async fn write_form(i: &ComponentInteraction, data: &Data) -> Result<Option<Value>, Error> {
    let (Some(pool), Some(access)) = (
        &data.shared.pg_pool,
        data.shared
            .choice_access(crate::services::chat::ids::channel_id(i.channel_id)),
    ) else {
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
        Some(pool) => {
            write(
                pool,
                data.shared
                    .choice_access(crate::services::chat::ids::channel_id(m.channel_id)),
                m,
                &data.provider,
            )
            .await
        }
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
) -> Result<Option<&'static str>, Error> {
    let (Some(access), Some(message)) = (access, &m.message) else {
        return Ok(None);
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
        return Ok(None);
    };
    let person = (index, m.user.id.get());
    taken(
        row.take(pool, person, Reply::Written(text), None).await,
        false,
    )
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
            let gone = |id: &str| question.is_none_or(|q| q.request.1 != id);
            if let Some(id) = card.live_question()
                && let Some(kept) = &card.prompt.kept
                && restore_question(&card.nonce, id, kept)
            {
                return Ok(Some(Duration::ZERO));
            }
            let asks = card.live_question().is_some();
            let missing = match card.hook() {
                Some(id) if asks => gone(id) && hook_server::permission_end(id).is_none(),
                Some(id) => old && gone(id),
                None => {
                    old && (seen.is_none()
                        || (card.recorded() || card.prompt.missing_start) && window.is_none())
                }
            };
            if missing && card.hook().and_then(hook_server::permission_end) != Some("expired") {
                let lost = self.lost.get_or_insert_with(Instant::now).elapsed();
                if let Some(left) = SEEN_AGAIN_WITHIN.checked_sub(lost) {
                    self.nonce = Some(card.nonce.clone());
                    return Ok(Some(left.min(RETRY)));
                }
                if let Some(id) = card.live_question().filter(|_| old) {
                    hook_server::stop_requests(&[id.to_owned()], Utc::now());
                }
            }
            if let Some(w) = &window
                && (old || w.opened != card.opened && w.record.is_none())
            {
                self.resume(row, w).await?;
            }
        }
        self.lost = None;
        let card = row.as_ref().map(|row| &row.card);
        let prompt = self.prompt(window.as_ref(), project, card).await?;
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
            if row.card.state == State::Closed
                && let Some(id) = row.card.live_question()
                && let Some((w, _)) = &now
                && w.question.as_ref().is_some_and(|q| q.request.1 == id)
            {
                hook_server::stop_requests(&[id.to_owned()], Utc::now());
            }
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
                    && let Some(access) = self.shared.choice_access(ChannelId::new(self.channel))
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
            && window.record.as_ref().is_some_and(|r| {
                matches!(
                    r.kind,
                    Some(BlockedKind::Permission | BlockedKind::Question)
                )
            })
            && prompt
                .reported_at
                .is_some_and(|stamp| self.covered_permission == Some((window.opened, stamp)));
        if !self.archived
            && !answered
            && !covered
            && let Some(access) = self.shared.choice_access(ChannelId::new(self.channel))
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
        card: Option<&Card>,
    ) -> Result<Option<Prompt>, Error> {
        if let Some(w) = window
            && let Some(WindowQuestion { request, .. }) = &w.question
            && let (_, id, ChoiceRequest::Survey(questions)) = request
            && let Some(card) = card.filter(|card| card.hook() == Some(id))
        {
            let answers = &card.answers;
            let valid = answers.len() < questions.len()
                && answers.iter().zip(questions).all(|(a, q)| q.accepts(a));
            return Ok(describe(w, project)
                .filter(|_| valid)
                .and_then(|first| answers.iter().try_fold(first, |p, _| p.following())));
        }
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
        let Some(mut prompt) = self.prompt(Some(window), project, Some(card)).await? else {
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
                if notice {
                    card.tool_permission = tool_permission(window);
                }
                if card.deadline.is_none() {
                    card.start_deadline();
                }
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
        let owner = self.shared.settings.read().await.owner_user_id;
        let mut card = Card {
            notified: owner.filter(|_| tool_permission(&window)),
            deadline: None,
            tool_question: tool_question(&window, &prompt),
            tool_permission: tool_permission(&window),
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
            answers: Vec::new(),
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
        card.start_deadline();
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
                let expired =
                    row.card.hook().and_then(hook_server::permission_end) == Some("expired");
                let why = match (ours, recorded || seen, row.card.state) {
                    _ if row.card.prompt.missing_start => "시작 대기가 끝났어요.",
                    _ if recorded && !ours => self.recorded_end(&row.card.nonce).await?,
                    (.., State::Sending) => DELIVERY_UNKNOWN,
                    _ if self.provider == ProviderKind::Codex
                        && row.card.hook().and_then(hook_server::permission_end)
                            == Some("stopped") =>
                    {
                        CODEX_UNANSWERED
                    }
                    _ if expired => EXPIRED,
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
                    _ if expired => Ended::ByAi,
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
                    card.tool_permission = tool_permission(window);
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
            State::Open => {
                let Some((deny, left)) = row.card.refusal_due() else {
                    return Ok(idle);
                };
                if !left.is_zero() {
                    return Ok(idle.min(left));
                }
                let owner = self.shared.settings.read().await.owner_user_id;
                let Some(owner) = owner else {
                    return Ok(idle);
                };
                row.change(&self.pool, |card| card.time_out(deny, owner))
                    .await?;
                Ok(Duration::ZERO)
            }
            State::Closed => Ok(idle),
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
        let Some(access) = self.shared.choice_access(ChannelId::new(self.channel)) else {
            return Ok(RETRY);
        };
        let seat = (access, self.channel.into());
        match deliver(&self.pool, seat, &self.provider, row, window).await? {
            Delivery::Later(wait) => Ok(wait),
            Delivery::Reopened => Ok(pg_wakeup::FALLBACK),
            Delivery::Ended(result, ended) => {
                self.finish(row, (result, ended), true, false).await?;
                self.resume_refused_turn(&row.card).await?;
                Ok(RETRY)
            }
        }
    }

    async fn resume_refused_turn(&self, card: &Card) -> Result<(), Error> {
        let refused = card.ended == Some(Ended::Answered) && card.timed_out();
        if !refused
            || self.provider != ProviderKind::Antigravity
            || active_project_thread(&self.pool, self.channel).await?
        {
            return Ok(());
        }
        let Some(owner) = self.shared.settings.read().await.owner_user_id else {
            return Ok(());
        };
        let channel = ChannelId::new(self.channel);
        let turn = reserve_headless_turn().turn_id(channel);
        let context = HeadlessProvenance {
            owner: (owner, "system"),
            source: Some("permission_timeout"),
            metadata: None,
            channel_hint: None,
            dm: None,
        }
        .json(&turn);
        let admitted = owner_admit_start(&self.shared, channel, (&turn, RESUME_REFUSED), context);
        let refused = match Box::pin(admitted).await {
            Some(Intake::Accepted) => return Ok(()),
            Some(Intake::Pending(pending)) => pending.to_string(),
            Some(Intake::Rejected(reason) | Intake::Unpublished(reason)) => reason,
            Some(Intake::Refused(reason)) => reason.as_str().to_owned(),
            None => "owner does not take this start".to_owned(),
        };
        tracing::warn!(channel = self.channel, %refused, "refused permission left its turn ended");
        Ok(())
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

pub fn spawn(shared: &Arc<SharedData>, provider: &ProviderKind) {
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
    use crate::services::chat::questions::deliver::{Sent, send};

    pub(in crate::services::chat) async fn queued_after_refusal(
        pool: &PgPool,
        provider: ProviderKind,
        card: &str,
    ) -> Vec<String> {
        use crate::domain::ids::UserId;
        use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
        use crate::services::chat::queue::input_owner::ingress::adopt;
        use crate::services::provider::CancelToken;

        let (nonce, _) = card.rsplit_once('-').unwrap();
        let row = Row::load(pool, nonce).await.unwrap().unwrap();
        let channel = ChannelId::new(row.card.channel);
        let mut shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
        Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
        shared.settings.write().await.owner_user_id = Some(77);
        adopt(&shared, &provider, channel).await.unwrap();
        let mailbox = shared.mailbox(channel);
        let (running, message) = (Arc::new(CancelToken::new()), MessageId::new(401));
        assert!(
            mailbox
                .try_start_turn(running, UserId::new(77), message)
                .await
        );
        let worker = Worker {
            shared,
            pool: pool.clone(),
            provider,
            channel: row.card.channel,
            nonce: None,
            posting: None,
            done: None,
            covered_permission: None,
            boot: Uuid::new_v4(),
            lost: None,
            preferred: None,
            archived: false,
        };
        worker.resume_refused_turn(&row.card).await.unwrap();
        let queued = mailbox.v2_request(|slot| {
            let items = slot.iter().flat_map(|owner| &owner.snapshot.items);
            Ok(items.map(|item| item.text.clone()).collect())
        });
        queued.await.unwrap()
    }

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
            answers: vec![],
            upload: None,
            result: None,
            prompt: describe(&window, false).unwrap(),
            home: None,
            tool_question: true,
            tool_permission: false,
            answer_request: None,
            answered_by: None,
            ended: None,
            notified: None,
            deadline: None,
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

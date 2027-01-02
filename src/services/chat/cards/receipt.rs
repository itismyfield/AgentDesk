use std::sync::{Arc, LazyLock, atomic::Ordering};

use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::db::chat_cards::{self as cards, Card};
use crate::domain::human_input::{CARD_ORIGIN, RETAINED_RESEND_ORIGIN, resend_message};
use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::provider::ProviderKind;
use crate::services::channel_roles::config_projection::{
    binding_provider, channel_has_agent_binding, find_channel_binding, known_thread_parent,
};
use crate::services::chat::a2ui::{CATALOG, Control, ModalForm, Surface, SurfaceError};
use crate::services::chat::models::canonical_known_model;
use crate::services::chat::questions::Input;
use crate::services::chat::shared_state::{ClaudeTurn, Messenger, RuntimeHttpCache};
use crate::services::chat::status::HealthRegistry;
use crate::services::chat::{Error, SharedData};
use crate::services::cluster::attachment_transfer::uploads::PendingUploads;
use crate::services::session_forwarding::encode_path_segment;
use crate::services::turn_summary_line::quota::claude_account_changed;

pub mod app;

pub(in crate::services::chat) fn bound_agent(id: ChannelId) -> Option<String> {
    let cfg = crate::config::runtime_config_optional()?;
    let (agent, ..) = find_channel_binding(&cfg, id, None)?;
    Some(agent.id.clone())
}

pub(in crate::services::chat) fn binding(id: ChannelId) -> Option<(String, ProviderKind)> {
    let cfg = crate::config::runtime_config_optional()?;
    let (agent, key, ch) = find_channel_binding(&cfg, id, None)?;
    Some((agent.id.clone(), binding_provider(agent, key, ch)?))
}

pub(in crate::services::chat) fn bound(id: u64, agent: &str) -> bool {
    bound_agent(id.into()).as_deref() == Some(agent)
}

const MENU_RESEND: u64 = 2;
pub(in crate::services::chat) const NOTICE: &str = "resend-notice";
pub const MISSING_FILES: &str = "첨부 파일을 찾을 수 없어요. 원래 글에서 다시 보내 주세요.";

pub(in crate::services::chat) fn menu_token(press: u64) -> String {
    uuid::Uuid::from_u64_pair(MENU_RESEND, press)
        .simple()
        .to_string()
}

fn resends(token: &str) -> bool {
    resend_message(token).is_some()
        || uuid::Uuid::parse_str(token).is_ok_and(|token| token.as_u64_pair().0 == MENU_RESEND)
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct ResendAttachments {
    uploads: PendingUploads,
    prompt: String,
}

pub(in crate::services::chat) fn resend_model(prompt: String, uploads: PendingUploads) -> Value {
    use crate::services::chat::input::input_payload::render_input_chunks;
    if uploads.is_empty() {
        return json!({"input":prompt});
    }
    let records: Vec<_> = uploads.iter().map(|file| file.history_record()).collect();
    json!({"input":render_input_chunks(&records, [], prompt.clone()),
        "resend":ResendAttachments { uploads, prompt }})
}

impl ResendAttachments {
    pub(in crate::services::chat) fn new(uploads: PendingUploads, prompt: String) -> Self {
        Self { uploads, prompt }
    }

    pub fn prompt(&self) -> &str {
        &self.prompt
    }

    pub async fn prepare(self, pool: &PgPool, channel: ChannelId) -> Option<String> {
        use crate::services::chat::input::input_payload::{
            prepare_busy_uploads, render_input_chunks,
        };
        use crate::services::cluster::attachment_transfer::uploads::Upload;
        for upload in &self.uploads {
            if let Upload::Local(record) = upload {
                let (record, bytes) = record.strip_suffix(" bytes)")?.rsplit_once(" (")?;
                let root = crate::services::chat::settings::channel_upload_dir(channel)?;
                let (_, name) = record.split_once(&format!(" → {}/", root.display()))?;
                let path = root.join(name);
                if path.parent() != Some(root.as_path()) {
                    return None;
                }
                let file = tokio::fs::symlink_metadata(path).await.ok()?;
                if !file.is_file() || file.len() != bytes.parse::<u64>().ok()? {
                    return None;
                }
            }
        }
        let files = prepare_busy_uploads(channel, &self.uploads, Some(pool))
            .await
            .ok()?;
        Some(render_input_chunks(&files, [], self.prompt))
    }
}

pub(in crate::services::chat) static ASK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:[?？]|까요|나요|습니까|어느 쪽|(?:골라|선택해|정해)\s*주세요|번호로 알려)")
        .unwrap()
});
pub(in crate::services::chat) static ITEM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\d+)[.)]\s+(.+)$").unwrap());

pub(in crate::services::chat) fn question(plain: &str) -> Option<&str> {
    plain
        .lines()
        .rev()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !ITEM.is_match(s))
        .take(2)
        .find(|s| ASK.is_match(s))
}

pub(in crate::services::chat) fn answer_token(id: u64) -> String {
    format!("a1157e12a1157e12{id:016x}")
}

pub(in crate::services::chat) fn continuation_token(message: u64) -> String {
    format!("{message:032x}")
}

pub(in crate::services::chat) enum By<'a> {
    Discord(u64),
    App {
        owner: u64,
        request: &'a str,
    },
    Auto {
        user: u64,
        input: u64,
        session: String,
        notice: String,
    },
}

#[derive(Clone, Copy)]
pub(in crate::services::chat) struct At<'a> {
    pub token: &'a str,
    pub revision: i64,
    pub index: usize,
    pub channel: ChannelId,
    pub message: MessageId,
}

pub(in crate::services::chat) struct Opened<'a> {
    pub at: At<'a>,
    pub parent: u64,
    pub surface: Surface,
    provider: &'a str,
    late: Option<String>,
}

impl Opened<'_> {
    pub(in crate::services::chat) fn copy_text(
        &self,
        index: usize,
    ) -> Result<Option<String>, SurfaceError> {
        match self.surface.controls()?.into_iter().nth(index) {
            Some(Control::Copy { text }) => Ok(Some(text)),
            _ => Ok(None),
        }
    }
}

pub(in crate::services::chat) enum Receipt {
    Recorded(String),
    Lost,
    Invalid,
}

fn late(asked_at: DateTime<Utc>, question: Option<&str>) -> Option<String> {
    let old = Utc::now() - asked_at > chrono::Duration::days(1);
    old.then(|| {
        let at = asked_at
            .with_timezone(&chrono::Local)
            .format("%-m월 %-d일 %H:%M");
        match question {
            Some(question) => format!("{at}에 올린 질문에 대한 답이에요.\n> {question}"),
            None => format!("{at}에 올린 카드에 대한 답이에요."),
        }
    })
}

pub(in crate::services::chat) async fn open<'a>(
    pool: &PgPool,
    at: At<'a>,
    provider: &'a str,
    enabled: impl FnOnce(u64, &str) -> bool,
) -> Result<Option<Opened<'a>>, Error> {
    let channel = i64::try_from(at.channel.get())?;
    let message = i64::try_from(at.message.get())?;
    if resend_message(at.token).is_some() {
        let place = (channel, message);
        cards::renew_notice(pool, at.token, at.revision, place, provider, NOTICE).await?;
    }
    open_current(pool, at, provider, true, enabled).await
}

pub(in crate::services::chat) async fn open_copy<'a>(
    pool: &PgPool,
    at: At<'a>,
    provider: &'a str,
    enabled: impl FnOnce(u64, &str) -> bool,
) -> Result<Option<Opened<'a>>, Error> {
    open_current(pool, at, provider, false, enabled).await
}

async fn open_current<'a>(
    pool: &PgPool,
    at: At<'a>,
    provider: &'a str,
    answer: bool,
    enabled: impl FnOnce(u64, &str) -> bool,
) -> Result<Option<Opened<'a>>, Error> {
    let channel = i64::try_from(at.channel.get())?;
    let message = i64::try_from(at.message.get())?;
    let row = sqlx::query_as::<_, (String, i64, Value, DateTime<Utc>, Option<String>)>(
        "SELECT agent_id,COALESCE(parent_channel_id,channel_id),snapshot,created_at,question
        FROM discord_chat_cards WHERE card_token=$1 AND revision=$2 AND status='active'
        AND channel_id=$3 AND card_message_id=$4 AND provider=$5
        AND (NOT $6 OR answerable_until IS NULL OR answerable_until>now())
        AND ($6 OR (discord_view='card' AND created_at>now()-interval '24 hours'))
        AND expires_at>now() AND delivery_state IN ('idle','confirmed')",
    )
    .bind(at.token)
    .bind(at.revision)
    .bind(channel)
    .bind(message)
    .bind(provider)
    .bind(answer)
    .fetch_optional(pool)
    .await?;
    let Some((_, parent, snapshot, asked_at, text)) =
        row.filter(|(agent, parent, ..)| enabled(*parent as u64, agent))
    else {
        return Ok(None);
    };
    let surface = Surface::publication(&snapshot)?;
    let paired =
        at.token == answer_token(at.message.get()) && surface.model()["question"].is_string();
    let question = text.as_deref().filter(|_| !paired).and_then(question);
    Ok(Some(Opened {
        at,
        parent: parent as u64,
        late: late(asked_at, question),
        surface,
        provider,
    }))
}

pub(in crate::services::chat) async fn accept(
    pool: &PgPool,
    by: By<'_>,
    card: Opened<'_>,
    input: Input,
) -> Result<Receipt, Error> {
    let form = match &input {
        Input::Form { .. } => card.form()?,
        _ => None,
    };
    let Opened {
        at,
        mut surface,
        provider,
        late,
        ..
    } = card;
    let pressed = if surface.id() == NOTICE {
        RETAINED_RESEND_ORIGIN
    } else {
        CARD_ORIGIN
    };
    let is_form = matches!(input, Input::Form { .. });
    let (origin, action) = match input {
        Input::Button => (pressed, surface.activate(at.index, None).ok()),
        Input::Choice { values } => (pressed, surface.activate(at.index, Some(&values)).ok()),
        Input::Form { values } => ("a2ui-modal", form.and_then(|form| fill(form, values))),
    };
    let Some((action, close)) = action else {
        return Ok(Receipt::Invalid);
    };
    let (user, request) = match &by {
        By::Discord(user) | By::Auto { user, .. } => (*user, None),
        By::App { owner, request } => (*owner, Some(*request)),
    };
    let token = at.token;
    let user = i64::try_from(user)?;
    let channel = i64::try_from(at.channel.get())?;
    let payload = if let Some(action) = action {
        let late = |text: String| match &late {
            Some(note) => format!("{note}\n\n{text}"),
            None => text,
        };
        let text = if resends(token) {
            surface.model()["input"]
                .as_str()
                .ok_or("missing card input")?
                .to_owned()
        } else if token == continuation_token(at.message.get()) {
            "이어서 진행해 주세요.".to_owned()
        } else if token == answer_token(at.message.get()) {
            let answer = surface.model()["answers"][at.index].as_str();
            let answer = answer.ok_or("missing answer")?;
            let question = surface.model()["question"].as_str();
            late(question.map_or(answer.into(), |question| format!("{question} → {answer}")))
        } else if is_form {
            late(action.to_string())
        } else {
            let prompt = surface
                .prompt_text(at.index, &action)
                .ok_or("missing card prompt")?;
            late(prompt)
        };
        let mut payload = json!({
            "origin_id":format!("{origin}:{token}:r{}:{}",at.revision+1,at.index),
            "text":text,"channel_id":channel.to_string(),"provider":provider,
            "author_discord_user_id":user.to_string(),"source":"a2ui_card","oneShot":close
        });
        if let By::Auto {
            input,
            session,
            notice,
            ..
        } = by
        {
            payload["auto_continue"] = json!(session);
            payload["input_id"] = json!(input);
            payload["notice"] = json!(notice);
        }
        if resends(token) && !surface.model()["resend"].is_null() {
            payload["resend"] = surface.model()["resend"].clone();
        }
        Some(payload)
    } else {
        None
    };
    let place = (channel, at.message.get() as i64, user);
    let snapshot = surface.snapshot();
    let from = (at.revision, request);
    let won = cards::press(pool, token, place, provider, from, snapshot, payload).await?;
    Ok(if won {
        Receipt::Recorded(token.to_owned())
    } else {
        Receipt::Lost
    })
}

pub(in crate::services::chat) async fn publish_button(
    pool: &PgPool,
    token: &str,
    at: (u64, Option<u64>, u64),
    owner: (&str, &str),
    (surface, label): (&str, &str),
) -> Result<(), Error> {
    let card = json!({"version":"1.0","createSurface":{"surfaceId":surface,"catalogId":CATALOG,"oneShot":true,
        "components":[{"id":"root","component":"Button","child":"label","action":{"event":{"name":surface}}},
            {"id":"label","component":"Text","text":label}]}});
    cards::publish(pool, token, at, owner, card).await?;
    Ok(())
}

async fn eligible(cache: &RuntimeHttpCache, channel: ChannelId, input: u64) -> Option<ClaudeTurn> {
    let turn = cache.claude_turns.get(&channel)?.value().clone();
    let shared = turn.shared.upgrade()?;
    let mailbox = shared.observed_mailbox(channel).await.ok()?;
    let queue = mailbox.unwrap_or_default();
    let active = queue.active_user_message_id.map(MessageId::get);
    let last = shared.last_message_ids.get(&channel).map(|id| *id);
    let model = turn.model.as_deref();
    let done = turn.cancel.is_completion_cleanup() && turn.cancel.cancel_source_kind().is_none();
    if turn.input != input
        || turn.cancel.cancelled.load(Ordering::Acquire) && !done
        || queue.queued_message
        || queue.queue_depth() > 0
        || active.is_some_and(|id| id != input)
        || last.is_some_and(|id| id > input)
        || model.is_some_and(|m| canonical_known_model(&ProviderKind::Claude, m).is_none())
    {
        return None;
    }
    Some(turn)
}

pub(in crate::services::chat) const CONTINUE: (&str, &str) = ("continue", "이어서 하기");

pub(in crate::services::chat) async fn accept_continuation(
    pool: &PgPool,
    channel: ChannelId,
    message: MessageId,
    by: By<'_>,
) -> Result<Receipt, Error> {
    let parent = known_thread_parent(channel).filter(|id| *id != channel.get());
    let Some(agent) = bound_agent(parent.map_or(channel, ChannelId::new)) else {
        return Ok(Receipt::Lost);
    };
    let token = continuation_token(message.get());
    let place = (channel.get(), parent, message.get());
    publish_button(pool, &token, place, (&agent, "claude"), CONTINUE).await?;
    let at = At {
        token: &token,
        revision: 0,
        index: 0,
        channel,
        message,
    };
    match open(pool, at, "claude", bound).await? {
        Some(card) => accept(pool, by, card, Input::Button).await,
        None => Ok(Receipt::Lost),
    }
}

pub async fn auto_continue(
    cache: &RuntimeHttpCache,
    (channel, input, message, notice): (ChannelId, u64, u64, String),
) -> Option<()> {
    eligible(cache, channel, input).await?;
    if claude_account_changed(channel.get()).await != Some(true) {
        return None;
    }
    let _handoff = crate::services::chat::session_transition::continuation_handoff(channel).await;
    let turn = eligible(cache, channel, input).await?;
    let shared = turn.shared.upgrade()?;
    let by = By::Auto {
        user: turn.user,
        input,
        session: turn.session,
        notice,
    };
    let pool = shared.pg_pool.clone()?;
    let receipt = accept_continuation(&pool, channel, message.into(), by)
        .await
        .inspect_err(|error| tracing::warn!(%error, "automatic continuation unavailable"))
        .ok()?;
    let Receipt::Recorded(token) = receipt else {
        return None;
    };
    tokio::spawn(async move { shared.deliver_card_answer(&pool, &token).await });
    Some(())
}

impl SharedData {
    pub(in crate::services::chat) async fn deliver_card_answer(
        &self,
        pool: &PgPool,
        token: &str,
    ) -> Result<bool, Error> {
        let messenger = self.runtime_ports.messenger;
        deliver(pool, &self.http, messenger, token, |channel| {
            self.delivery_ready(channel)
        })
        .await
    }
}

#[derive(Debug, thiserror::Error)]
#[error("card delivery unanswered: {0}")]
pub(in crate::services::chat) struct Unanswered(String);

pub(in crate::services::chat) async fn delivery(
    pool: &PgPool,
    token: &str,
) -> Result<(String, Option<String>), Error> {
    sqlx::query_as(
        "SELECT delivery_state,pending_payload->>'refused' FROM discord_chat_cards WHERE card_token=$1",
    )
    .bind(token)
    .fetch_one(pool)
    .await
    .map_err(Into::into)
}

pub(in crate::services::chat) async fn pending_card(
    pool: &PgPool,
    token: &str,
) -> Result<Option<Card>, Error> {
    sqlx::query_as::<_, Card>("SELECT agent_id,channel_id,card_message_id,revision,displayed_revision,snapshot,
        status='closed' AS closed,CASE WHEN delivery_state='pending' THEN pending_payload END AS pending,
        delivery_state,COALESCE(split_part(pending_origin,':',4),'0')::int AS pressed,
        pending_payload->>'refused' AS refused, COALESCE(pending_payload ? 'auto_continue',false) AS automatic,
        pending_payload->>'restored_notice' AS restored_notice,kind IS NOT NULL AS app,discord_view
        FROM discord_chat_cards WHERE card_token=$1 AND (delivery_state='pending' OR displayed_revision<revision) AND expires_at>now()")
        .bind(token).fetch_optional(pool).await.map_err(Into::into)
}

pub(in crate::services::chat) async fn deliver(
    pool: &PgPool,
    cache: &RuntimeHttpCache,
    messenger: fn(ChannelId) -> Messenger,
    token: &str,
    delivery_ready: impl Fn(ChannelId) -> bool,
) -> Result<bool, Error> {
    let read = || pending_card(pool, token);
    let Some(mut card) = read().await? else {
        return Ok(true);
    };
    let edit = async |card: &Card| {
        if card.displayed_revision < card.revision {
            let draw = messenger(ChannelId::new(card.channel_id as u64)).draw_card;
            if let Err(error) = draw(cache, pool, token, card).await {
                tracing::warn!(%error,"card edit deferred");
            }
        }
    };
    if let Some(body) = card.pending.take() {
        let channel = ChannelId::new(card.channel_id as u64);
        if !delivery_ready(channel) {
            edit(&card).await;
            return Ok(true);
        }
        let stale = if let Some(id) = body["input_id"].as_u64() {
            eligible(cache, channel, id).await.is_none()
        } else {
            false
        };
        if !delivery_ready(channel) {
            edit(&card).await;
            return Ok(true);
        }
        if stale {
            let origin = body["origin_id"].as_str();
            cards::settle(pool, origin, "pending", "idle", false, Some(json!({}))).await?;
        } else {
            let agent = encode_path_segment(&card.agent_id);
            let path = format!("/api/agents/{agent}/turn/deliver");
            let post = crate::services::chat::local_api::post_card_input(&path, &body);
            let sent = async {
                let response = post.await.map_err(Unanswered)?;
                let status = response.status().as_u16();
                let result = response.json::<Value>().await;
                let result = result.map_err(|error| Unanswered(error.to_string()))?;
                if result["remote"] != true {
                    for previous in ["pending", "unknown"] {
                        settle(pool, &body, status, &result, previous).await?;
                    }
                }
                Ok::<_, Error>(())
            };
            let (sent, ()) = tokio::join!(sent, edit(&card));
            sent?;
        }
        let Some(current) = read().await?.filter(|c| c.revision == card.revision) else {
            return Ok(true);
        };
        if current.pending.is_some() {
            return Err("card delivery pending".into());
        }
        card = current;
    }
    edit(&card).await;
    if card.delivery_state == "unknown" {
        return Err("card delivery unconfirmed".into());
    }
    Ok(card.refused.is_none())
}

pub async fn settle(
    pool: &PgPool,
    body: &Value,
    status: u16,
    result: &Value,
    previous: &str,
) -> Result<(), Error> {
    let rejected = matches!(status, 400 | 403 | 404 | 422);

    let (state, refused) = match result["delivery"].as_str().or(result["error"].as_str()) {
        Some("started" | "queued" | "injected") => ("confirmed", None),
        Some("unconfirmed" | "admission_unknown") => ("unknown", None),
        Some("attachment_unavailable") => ("idle", Some(MISSING_FILES)),
        Some("author_not_allowed") => {
            ("idle", Some("보내지 못함: 여기에 글을 보낼 권한이 없어요."))
        }
        _ if rejected => ("idle", Some("보내지 못함: 이 채널은 글을 받지 않아요.")),
        _ => return Err("card delivery pending".into()),
    };
    let closed = state == "confirmed" && body["oneShot"] == true;
    let refusal = refused.map(|reason| json!({"refused":reason}));
    let origin = body["origin_id"].as_str();
    cards::settle(pool, origin, previous, state, closed, refusal).await?;
    Ok(())
}

pub fn recover(shared: &Arc<SharedData>, registry: &Arc<HealthRegistry>) {
    let (shared, registry) = (Arc::downgrade(shared), Arc::downgrade(registry));
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(15));
        loop {
            tick.tick().await;
            let (Some(s), Some(r)) = (shared.upgrade(), registry.upgrade()) else {
                break;
            };
            let Some(pool) = &s.pg_pool else { break };
            if let Err(error) = cards::expire_answers(pool, s.provider.as_str()).await {
                tracing::warn!(%error,"answer expiration deferred");
            }
            if let Err(error) = cards::app::reconcile(pool, s.provider.as_str()).await {
                tracing::warn!(%error,"card delivery check deferred");
            }
            let rows = sqlx::query_as::<_, (String, i64)>(
                "SELECT card_token,COALESCE(parent_channel_id,channel_id)
                FROM discord_chat_cards WHERE provider=$1 AND expires_at>now()
                AND (delivery_state='pending' OR displayed_revision<revision)",
            )
            .bind(s.provider.as_str())
            .fetch_all(pool)
            .await;
            let Ok(rows) = rows else {
                tracing::warn!("card recovery query failed");
                continue;
            };
            if !s.http.archived_cards.is_empty() {
                let pending: std::collections::HashSet<_> =
                    rows.iter().map(|(token, ..)| token).collect();
                s.http
                    .archived_cards
                    .retain(|token, _| pending.contains(token));
            }
            for (token, parent) in rows {
                let id = ChannelId::new(parent as u64);
                if channel_has_agent_binding(id, None)
                    && r.shared_for_provider_on_channel(&s.provider, id)
                        .await
                        .is_some_and(|bot| Arc::ptr_eq(&s, &bot))
                    && let Err(error) = s.deliver_card_answer(pool, &token).await
                {
                    tracing::warn!(%error,"card recovery deferred");
                }
            }
        }
    });
}

pub(in crate::services::chat) struct Form {
    pub form: ModalForm,
    close: bool,
    selections: serde_json::Map<String, Value>,
}

impl Opened<'_> {
    pub(in crate::services::chat) fn form(&self) -> Result<Option<Form>, SurfaceError> {
        let Some(Control::Modal {
            form,
            close,
            selections,
            ready: true,
        }) = self.surface.controls()?.into_iter().nth(self.at.index)
        else {
            return Ok(None);
        };
        Ok(Some(Form {
            form,
            close,
            selections,
        }))
    }
}

fn fill(form: Form, mut values: serde_json::Map<String, Value>) -> Option<(Option<Value>, bool)> {
    let fields = &form.form.fields;
    if fields.len() != values.len() || values.values().any(|value| !value.is_string()) {
        return None;
    }
    for field in fields {
        let value = values.get_mut(&field.id)?;
        if value.as_str()?.encode_utf16().count() > 4000 || field.required && value == "" {
            return None;
        }
        if field.number {
            let raw = value.as_str().unwrap_or_default().trim();
            *value = if raw.is_empty() && !field.required {
                Value::Null
            } else {
                modal_number(raw)?
            };
        }
    }
    values.extend(form.selections);
    Some((Some(Value::Object(values)), form.close))
}

fn modal_number(value: &str) -> Option<Value> {
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A-?(?:(?:[0-9]+|[0-9]{1,3}(?:,[0-9]{3})+)(?:\.[0-9]+)?|\.[0-9]+)\z")
            .expect("valid decimal format")
    });
    if !NUMBER.is_match(value) {
        return None;
    }
    let value = value.replace(',', "");
    value
        .parse::<i64>()
        .map(|n| json!(n))
        .ok()
        .or_else(|| value.parse::<u64>().map(|n| json!(n)).ok())
        .or_else(|| {
            value
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .map(|n| json!(n))
        })
}

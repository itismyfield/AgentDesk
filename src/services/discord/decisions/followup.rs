use crate::domain::ids::ChannelId;
use crate::domain::outbound::outbox::CardNotice;
use crate::services::chat::ids;
use crate::services::chat::status::HealthRegistry;
use crate::services::routines::discord_port::{RoutineInputClaim, RoutineTurnStartRequest};
use poise::serenity_prelude as discord;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::runtime::{self, Post};
use super::{publication, requester};
use crate::db::decisions::{discussion, requests};
use crate::db::postgres::PooledAdvisoryLock;
use crate::services::chat::outbound::bot_http::BotHandles;
use crate::services::chat::{Error, decision_forums};
const BODY_LIMIT: usize = 1_800;
const UNANSWERED: (&str, &str) = ("notice", "unanswered-1");
pub const UNANSWERED_BODY: &str = "아직 답이 없어요. 위 선택지에서 골라 주세요.";
pub const FILES_DROPPED_BODY: &str = "파일은 전달되지 않아요.";
pub const OPINION_DELIVERED: &str = "의견 전달됨";
const UNANSWERED_AFTER_MINUTES: i32 = 60;
const UNANSWERED_WITHIN_MINUTES: i32 = 24 * 60;

#[derive(sqlx::FromRow)]
struct FollowupRow {
    place: String,
    request_id: Uuid,
    followup_id: Uuid,
    reference_message_id: Option<String>,
    kind: String,
    idempotency_key: String,
    body_sha256: String,
}

use super::project::settlement::{RESULT, digest, queue, result_line};
pub use super::project::settlement::{Refused, close_locked, result_locked};
fn checked(body: &str) -> Result<&str, Refused> {
    let body = body.trim();
    if body.is_empty() {
        return Err(Refused::Invalid("body_required"));
    }
    if body.encode_utf16().count() > BODY_LIMIT {
        return Err(Refused::Invalid("decision_post_too_long"));
    }
    Ok(body)
}

async fn lock_owned(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    capability_sha256: &str,
) -> Result<(Option<String>, Option<String>), Refused> {
    let held: Option<Option<String>> = sqlx::query_scalar(
        "SELECT conclusion FROM decision_requests
         WHERE request_id = $1 AND capability_sha256 = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(capability_sha256)
    .fetch_optional(&mut **tx)
    .await?;
    let conclusion = held.ok_or(Refused::NotOwner)?;
    let posted: Option<String> = sqlx::query_scalar(
        "SELECT p.state FROM decision_publication_status p JOIN decision_requests r USING (request_id)
         WHERE p.request_id = $1 AND p.state NOT IN ('pending','post_failed') AND r.forum_deleted_at IS NULL",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok((conclusion, posted))
}

pub async fn reply(
    pool: &PgPool,
    (id, capability_sha256): (Uuid, &str),
    key: Option<&str>,
    body: &str,
) -> Result<bool, Refused> {
    let mut tx = pool.begin().await?;
    let (_, posted) = lock_owned(&mut tx, id, capability_sha256).await?;
    let body = checked(body)?;
    if posted.as_deref() != Some("disabled") {
        return Err(Refused::Conflict("decision_not_published"));
    }
    let digest = digest(body);
    let key = key
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .unwrap_or(&digest);
    let created = queue(&mut tx, id, ("reply", key), body, None).await?;
    tx.commit().await?;
    Ok(created)
}

pub async fn close(
    pool: &PgPool,
    (id, capability_sha256): (Uuid, &str),
    conclusion: &str,
) -> Result<bool, Refused> {
    let mut tx = pool.begin().await?;
    let (held, posted) = lock_owned(&mut tx, id, capability_sha256).await?;
    let conclusion = checked(conclusion)?;
    if let Some(held) = held {
        return match held == conclusion {
            true => Ok(false),
            false => Err(Refused::Conflict("decision_already_closed")),
        };
    }
    close_locked(tx, id, conclusion, posted.is_some()).await
}

const RESULT_DUE: (&str, &str) = ("notice", "result-overdue-1");

pub async fn result(
    pool: &PgPool,
    (id, capability_sha256): (Uuid, &str),
    body: &str,
) -> Result<bool, Refused> {
    let mut tx = pool.begin().await?;
    let (held, posted) = lock_owned(&mut tx, id, capability_sha256).await?;
    if body.chars().any(char::is_control) || body.contains(['\u{2028}', '\u{2029}']) {
        return Err(Refused::Invalid("decision_result_one_line"));
    }
    let body = checked(body)?;
    if !discussion::result_ready(&mut tx, id).await? {
        return Err(Refused::Conflict("decision_selection_unsettled"));
    }
    if let Some(held) = held {
        let stored: Option<String> = sqlx::query_scalar(
            "SELECT body_sha256 FROM decision_followups WHERE request_id = $1
             AND kind = $2 AND idempotency_key = $3",
        )
        .bind(id)
        .bind(RESULT.0)
        .bind(RESULT.1)
        .fetch_optional(&mut *tx)
        .await?;
        return if held == body && stored.as_deref() == Some(digest(&result_line(body)).as_str()) {
            Ok(false)
        } else {
            Err(Refused::Conflict("decision_already_closed"))
        };
    }
    if posted.as_deref() != Some("disabled") {
        return Err(Refused::Conflict("decision_not_published"));
    }
    result_locked(tx, id, body).await
}

pub async fn notify_settled(pool: &PgPool, id: Uuid) -> Result<(), Error> {
    let settled: Vec<(String, Option<String>, String)> = sqlx::query_as(
        "SELECT COALESCE(e.source_message_id, e.event_id::TEXT), e.source_message_id, a.state
         FROM decision_input_events e
         JOIN decision_delivery_attempts a USING (event_id)
         WHERE e.request_id = $1 AND e.kind = 'opinion'
           AND a.state IN ('delivered', 'failed', 'unknown_closed')
           AND a.detail IS DISTINCT FROM 'request_closed'
           AND NOT EXISTS (SELECT 1 FROM decision_followups f
                           WHERE f.request_id = $1 AND f.kind = 'notice'
                             AND f.idempotency_key =
                                 COALESCE(e.source_message_id, e.event_id::TEXT))",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    for (key, message, state) in settled {
        let body = match state.as_str() {
            "delivered" => OPINION_DELIVERED,
            "failed" => "의견 전달 실패 · 다시 남겨 주세요",
            _ => "의견 전달 여부 미확인",
        };
        let mut tx = pool.begin().await?;
        let notice = ("notice", key.as_str());
        (queue(&mut tx, id, notice, body, message.as_deref()).await)
            .map_err(|error| format!("decision notice: {error:?}"))?;
        tx.commit().await?;
    }
    Ok(())
}

pub async fn notify_files_dropped(
    pool: &PgPool,
    id: Uuid,
    message: discord::MessageId,
) -> Result<(), Error> {
    let (key, reference) = (format!("files-{message}"), message.to_string());
    let mut tx = pool.begin().await?;
    let notice = ("notice", key.as_str());
    (queue(&mut tx, id, notice, FILES_DROPPED_BODY, Some(&reference)).await)
        .map_err(|error| format!("decision notice: {error:?}"))?;
    Ok(tx.commit().await?)
}

async fn lock_unanswered(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query("SELECT 1 FROM decision_requests WHERE request_id = $1 FOR UPDATE")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM decision_requests r
          WHERE r.request_id = $1 AND NOT r.record_only AND r.closed_at IS NULL
            AND COALESCE(r.expires_at > clock_timestamp(), TRUE)
            AND NOT EXISTS (SELECT 1 FROM decision_input_events e
                             WHERE e.request_id = r.request_id))",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await
}

pub async fn remind_unanswered(pool: &PgPool, id: Uuid) -> Result<bool, Error> {
    let mut tx = pool.begin().await?;
    let due: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM decision_publications
          WHERE request_id = $1 AND place='forum' AND deleted_at IS NULL AND state = 'disabled'
            AND started_at BETWEEN NOW() - make_interval(mins => $2)
                               AND NOW() - make_interval(mins => $3))",
    )
    .bind(id)
    .bind(UNANSWERED_WITHIN_MINUTES)
    .bind(UNANSWERED_AFTER_MINUTES)
    .fetch_one(&mut *tx)
    .await?;
    if !due || !lock_unanswered(&mut tx, id).await? {
        return Ok(false);
    }
    let created = queue(&mut tx, id, UNANSWERED, UNANSWERED_BODY, None)
        .await
        .map_err(|error| format!("decision reminder: {error:?}"))?;
    tx.commit().await?;
    Ok(created)
}

pub(crate) fn blocking_payload(request: &requests::RequestRow) -> Option<String> {
    let id = |id: &Option<String>| id.as_ref()?.parse::<u64>().ok().filter(|n| *n != 0);
    let (guild, channel, message) = if request.place == "dm" {
        (
            "@me".to_owned(),
            id(&request.dm_channel_id)?,
            id(&request.dm_message_id)?,
        )
    } else {
        (
            id(&request.publication.guild_id)?.to_string(),
            id(&request.publication.forum_thread_id)?,
            id(&request.publication.forum_message_id)?,
        )
    };
    let title = crate::utils::redact::redact_text_with_identity(&request.title)
        .replace(char::is_control, " ")
        .replace(['\u{2028}', '\u{2029}'], " ");
    (!title.trim().is_empty()).then(|| {
        format!(
            "{}\nhttps://discord.com/channels/{guild}/{channel}/{message}",
            title.trim()
        )
    })
}

type SendResult = (&'static str, &'static str);

pub(crate) async fn dispatch_blocking<F>(
    pool: &PgPool,
    (request, claim): (Uuid, Uuid),
    place: &str,
    send: impl FnOnce() -> F,
) -> Result<(), Error>
where
    F: std::future::Future<Output = SendResult>,
{
    let mut tx = pool.begin().await?;
    let (status, reason) = if discussion::lock_blocking(&mut tx, request, place).await? {
        tx.commit().await?;
        let result = send().await;
        tx = pool.begin().await?;
        result
    } else {
        ("skipped", "decision_no_longer_waiting")
    };
    discussion::finish_blocking(&mut tx, claim, (status, reason)).await?;
    tx.commit().await?;
    Ok(())
}

pub(crate) async fn send_blocking_imessage(
    config: Option<&crate::config::decisions::BlockingImessage>,
    recipient: Option<discord::UserId>,
    body: Option<&str>,
) -> SendResult {
    let Some(recipient) = recipient else {
        return ("failed", "recipient_not_allowed");
    };
    let Some(config) = config else {
        return ("failed", "imessage_not_configured");
    };
    let Some(person) = config
        .people_by_user_id
        .get(&recipient.to_string())
        .filter(|person| {
            !person.trim().is_empty()
                && !person.starts_with('-')
                && !person.chars().any(char::is_control)
        })
    else {
        return ("failed", "recipient_not_mapped");
    };
    let Some(body) = body else {
        return ("failed", "decision_address_unavailable");
    };
    if !config.script.is_absolute() {
        return ("failed", "imessage_script_not_configured");
    }
    use crate::services::process::{
        GroupStop, capture_group_output, configure_child_process_group,
    };
    let mut command = std::process::Command::new("python3");
    command
        .arg(&config.script)
        .args(["send", "--person", person.as_str(), "--text", body])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    configure_child_process_group(&mut command);
    let waiting = std::sync::Arc::new(());
    let waiter = std::sync::Arc::downgrade(&waiting);
    let outcome = tokio::task::spawn_blocking(move || {
        let child = command.spawn()?;
        let limit = std::time::Duration::from_secs(75);
        capture_group_output(child, limit, 0, || waiter.strong_count() == 0)
    })
    .await;
    drop(waiting);
    match outcome {
        Ok(Ok(output)) if output.stop == GroupStop::Exited => match output.status.code() {
            Some(0) => ("sent", "delivered"),
            Some(1) => ("failed", "sender_failed"),
            Some(2) => ("failed", "sender_invalid_input"),
            Some(4) => ("failed", "sender_not_configured"),
            _ => ("uncertain", "delivery_unconfirmed"),
        },
        Ok(Ok(_)) => ("uncertain", "sender_timeout"),
        Ok(Err(_)) => ("failed", "sender_unavailable"),
        Err(_) => ("uncertain", "delivery_unconfirmed"),
    }
}

pub async fn remind_result(pool: &PgPool, id: Uuid) -> Result<bool, Error> {
    let mut tx = pool.begin().await?;
    if !discussion::lock_result_due(&mut tx, id).await? {
        return Ok(false);
    }
    let body = format!("결정 #{id} 결과가 하루째 없어요. 논의 글을 확인해 주세요.");
    let created = queue(&mut tx, id, RESULT_DUE, &body, None)
        .await
        .map_err(|error| format!("decision result reminder: {error:?}"))?;
    tx.commit().await?;
    Ok(created)
}

pub async fn unconfirmed(
    pool: &PgPool,
    id: Uuid,
    place: &str,
) -> Result<Vec<(Uuid, i64)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT f.followup_id, f.outbox_id FROM decision_followups f
         JOIN message_outbox o ON o.id = f.outbox_id
         WHERE f.request_id = $1 AND f.place=$4 AND o.transport_state IN ('posting', 'unknown')
           AND NOT (f.kind = $2 AND f.idempotency_key = $3)",
    )
    .bind(id)
    .bind(RESULT_DUE.0)
    .bind(RESULT_DUE.1)
    .bind(place)
    .fetch_all(pool)
    .await
}

pub async fn confirm(
    pool: &PgPool,
    posted: &[(Uuid, i64)],
    message: &discord::Message,
) -> Result<(), sqlx::Error> {
    let ours = |(id, _): &&(Uuid, i64)| message.content.ends_with(&footer(*id));
    let Some((_, outbox_id)) = posted.iter().find(ours).filter(|_| message.author.bot) else {
        return Ok(());
    };
    let message_id = message.id.to_string();
    crate::services::message_outbox::routine_incident::confirm(pool, *outbox_id, &message_id).await
}

fn footer(id: Uuid) -> String {
    format!("-# {id}")
}

pub async fn send(
    registry: &HealthRegistry,
    bots: &BotHandles,
    pool: &PgPool,
    outbox_id: i64,
    body: &str,
) -> (String, String) {
    let found: Result<Option<FollowupRow>, _> = sqlx::query_as(
        "SELECT place, request_id, followup_id, reference_message_id, kind, idempotency_key, body_sha256
         FROM decision_followups WHERE outbox_id = $1",
    )
    .bind(outbox_id)
    .fetch_optional(pool)
    .await;
    let deferred = |error: String| ("409 Conflict".to_string(), error);
    let row = match found {
        Ok(Some(found)) => found,
        Ok(None) => {
            return (
                "422 Unprocessable Entity".into(),
                "no decision followup".into(),
            );
        }
        Err(error) => return deferred(error.to_string()),
    };
    let lock =
        match PooledAdvisoryLock::acquire(pool, runtime::LOCK, &row.request_id.to_string()).await {
            Ok(lock) => lock,
            Err(error) => return deferred(error.to_string()),
        };
    let sent = post(registry, bots, pool, row, body).await;
    if let Err(error) = lock.unlock().await {
        tracing::warn!(%error, "decision lock release failed; the session end frees it");
    }
    runtime::wake();
    match sent {
        Ok(receipt) => ("200 OK".into(), receipt.to_string()),
        Err(Post::Unconfirmed(error)) => ("502 Bad Gateway".into(), error.to_string()),
        Err(Post::Deleted) => ("404 Not Found".into(), "Discord 결정 글 삭제".into()),
        Err(Post::NotSent(error)) => deferred(error.to_string()),
        Err(Post::Answered) => (
            "422 Unprocessable Entity".into(),
            "decision already answered".into(),
        ),
        Err(Post::Replied(status, error)) => match status {
            Some(400 | 401 | 403 | 404) => ("403 Forbidden".into(), error),
            _ => ("502 Bad Gateway".into(), error),
        },
    }
}

fn replied(error: discord::Error) -> Post {
    Post::Replied(decision_forums::status(&error), error.to_string())
}

async fn post(
    registry: &HealthRegistry,
    bots: &BotHandles,
    pool: &PgPool,
    row: FollowupRow,
    body: &str,
) -> Result<serde_json::Value, Post> {
    let kind = (row.kind.as_str(), row.idempotency_key.as_str());
    let (reminds, result, overdue) = (kind == UNANSWERED, kind == RESULT, kind == RESULT_DUE);
    let pings = kind.0 != "notice" && !result;
    let followup = row.followup_id;
    let request = requests::load_place(pool, row.request_id, &row.place)
        .await?
        .ok_or("decision request unavailable")?;
    if request.post_deleted
        || request.publication.publication == requests::PublicationState::PostFailed
    {
        return Err(Post::Deleted);
    }
    if request.publication.publication != requests::PublicationState::Disabled {
        return Err(Post::NotSent("decision publication pending".into()));
    }
    if row.place == "dm" && kind.0 == "notice" {
        return Err(Post::Deleted);
    }
    let route = if overdue {
        Some(requester::route(pool, &request).await?)
    } else {
        None
    };
    let (logical, provider) = match &route {
        Some(route) => (route.parent, route.provider.clone()),
        None => runtime::binding(pool, &request).await?,
    };
    let shared = registry.bound(logical, &provider).await?;
    let ctx = crate::services::chat::outbound::bot_http::context(&shared.http);
    let ctx = ctx.ok_or("decision bot unavailable")?;
    if row.body_sha256 != digest(body) {
        return Err(Post::NotSent("decision followup body changed".into()));
    }
    if (result || overdue || row.place == "dm")
        && (ctx.http.application_id().is_none()
            || request.provider_bot_id.as_deref()
                != Some(ctx.cache.current_user().id.to_string().as_str())
            || request.provider_application_id.as_deref()
                != ctx
                    .http
                    .application_id()
                    .map(|id| id.to_string())
                    .as_deref())
    {
        return Err(Post::NotSent("decision provider identity changed".into()));
    }
    let audience = publication::Audience::of(&shared, &request)
        .await
        .ok_or("decision owner unavailable")?;
    let receipt = |message: discord::Message| serde_json::json!({"ok": true, "message_id":message.id.to_string()});
    if row.place == "dm" {
        if audience.recipient.is_none() {
            return Err(Post::NotSent("decision recipient no longer allowed".into()));
        }
        let channel: discord::ChannelId = publication::parsed(&request.dm_channel_id)?;
        let payload = serde_json::json!({
            "content":format!("{body}\n{}",footer(followup)),
            "message_reference":{"message_id":request.dm_message_id},
            "allowed_mentions":{"parse":[],"replied_user":false},
            "flags":4096,
        });
        return crate::services::chat::http::post_message(
            &ctx.http,
            ids::channel_id(channel),
            payload,
        )
        .await
        .map(receipt)
        .map_err(replied);
    }
    let current = publication::read_thread(&ctx.http, &request).await?;
    if let Some(route) = route {
        if shared.restart.input_grants.stopped()
            || crate::db::global_stop::current(pool).await?.is_some()
        {
            return Err(Post::NotSent("decision input stopped".into()));
        }
        let id = request.request_id;
        let mut reservation = pool.begin().await?;
        if !discussion::lock_result_due(&mut reservation, id).await? {
            return Err(Post::Answered);
        }
        let notice = notice(
            &route,
            pool,
            &ctx.http,
            &shared.token_hash,
            current.guild_id.get(),
            id,
            body,
        )
        .await?;
        if let Some(turn) = notice {
            let turn_id = registry.remind(turn).await?;
            return Ok(serde_json::json!({"ok":true,"turn_id":turn_id}));
        }
        let link = publication::post_url(&request.publication);
        let link = link.map(|url| ("결정 보기".into(), url));
        let card = CardNotice::new("decision_result", request.title.clone(), None, link);
        let (guild, key) = (current.guild_id.get(), followup.to_string());
        return crate::services::chat::delegation_card::send_notice(
            &ctx.http, logical, &card, guild, &key,
        )
        .await
        .map(receipt)
        .map_err(replied);
    }
    let pinged = ((pings || reminds) && publication::can_ping(&ctx.http, &request).await)
        .then(|| audience.notification_recipient(request.blocking))
        .flatten();
    let mut reservation;
    if reminds {
        reservation = pool.begin().await?;
        if !lock_unanswered(&mut reservation, request.request_id).await? {
            return Err(Post::Answered);
        }
    } else if request.lifecycle == requests::Lifecycle::Closed {
        discussion::reopen_moderation(pool, request.request_id).await?;
    }
    let thread = publication::open_thread(bots, current).await?;
    let reply_to = row
        .reference_message_id
        .as_deref()
        .map(str::parse)
        .transpose()?;
    let prefix = publication::mention(pinged);
    let text = format!("{prefix}{body}\n{}", footer(followup));
    crate::services::chat::http::send_channel_message_pinging_only(
        &ctx.http,
        ids::channel_id(thread),
        &text,
        reply_to,
        pinged.map(ids::user_id),
        None,
    )
    .await
    .map(receipt)
    .map_err(replied)
}

async fn notice(
    route: &requester::Route,
    pool: &PgPool,
    http: &std::sync::Arc<discord::Http>,
    bot: &str,
    guild: u64,
    id: uuid::Uuid,
    body: &str,
) -> Result<Option<RoutineTurnStartRequest>, Error> {
    use crate::domain::channel::ChannelKind;
    use crate::services::chat::agentdesk_config::thread_inheritance_enabled;
    use crate::services::chat::ids::channel_info;
    use crate::services::chat::outbound::channel::timed_channel_read;
    use crate::services::session_host::surface_policy::VerifiedSurface;
    use crate::services::tui_o::cutover::writer_policy_channel;

    let parent = route.parent.get();
    let read = |id| timed_channel_read(http, id, "decision_target");
    let discord::Channel::Guild(info) = read(route.parent).await? else {
        return Err("decision parent unavailable".into());
    };
    let info = channel_info(&info);
    if info.id.get() != parent
        || info.kind != ChannelKind::Other
        || info.guild_id != guild
        || info.closed
        || info.private
        || writer_policy_channel(parent) != parent
    {
        return Err("decision parent changed".into());
    }
    let Some((channel, session)) = route.live_session(pool, id, bot).await? else {
        return Ok(None);
    };
    let provider = route.provider.as_str();
    if channel != parent {
        if !thread_inheritance_enabled(route.parent, Some(&info.name)) {
            return Ok(None);
        }
        let current = match read(ChannelId::new(channel)).await {
            Ok(discord::Channel::Guild(thread)) => thread,
            Err(discord::Error::Http(error))
                if error.status_code() == Some(discord::StatusCode::NOT_FOUND) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error.into()),
            _ => return Err("decision thread unavailable".into()),
        };
        let thread = channel_info(&current);
        let policy = writer_policy_channel(channel);
        if thread.id.get() != channel
            || thread.guild_id != guild
            || VerifiedSurface::checked_parent(&thread) != Some(parent)
            || (policy != channel && policy != parent)
        {
            return Err("decision thread changed".into());
        }
        let meta = current
            .thread_metadata
            .ok_or("decision thread metadata missing")?;
        if thread.private || meta.locked {
            return Ok(None);
        }
        if meta.archived
            && !crate::services::chat::thread_api::set_archived(
                http,
                ChannelId::new(channel),
                false,
                false,
            )
            .await?
        {
            return Ok(None);
        }
    }
    let (db, kind, bot) = (pool.clone(), provider.to_owned(), bot.to_owned());
    let admission = RoutineInputClaim::new(move || {
        let (db, kind, bot) = (db.clone(), kind.clone(), bot.clone());
        Box::pin(async move {
            Ok(crate::db::global_stop::current(&db).await?.is_none()
                && discussion::live_session(&db, id, channel, &kind, &bot).await? == Some(session))
        })
    });
    Ok(Some(RoutineTurnStartRequest {
        admission,
        interrupt_policy: Some(crate::domain::agent_handoff::InterruptPolicy::NextTurn),
        provider: provider.to_owned(),
        parent_channel_id: parent,
        channel_id: channel,
        prompt: format!(
            "{body} 처리 내용을 확인한 뒤 agentdesk decision result {id} \"처리 결과\"로 기록해 주세요."
        ),
        origin_id: format!("{}{id}", discussion::RESULT_ORIGIN),
    }))
}

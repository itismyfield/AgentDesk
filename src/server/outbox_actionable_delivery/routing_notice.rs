use sqlx::PgPool;

use super::PendingMessageOutboxRow;
use crate::services::chat::status::HealthRegistry;
use crate::services::cluster::intake_router_hook::owner_record::event::{self, Step};
use crate::services::turn_summary_line::{INTERRUPTED_TITLE, NEW_CHAT_TITLE, UNCONFIRMED_TITLE};

pub(super) const UNRESOLVED: &str = "409 Conflict";

pub(super) fn notice(row: &PendingMessageOutboxRow) -> Option<(String, &str)> {
    let body = row.content.as_str();
    let routine = |name: &str| format!("{name} · <t:{}:t>", row.claimed_at.timestamp());
    let session = row.session_key.as_deref().unwrap_or_default();
    let origin = session
        .strip_prefix("tui_o:")
        .and_then(|s| s.split(':').next());
    let title = match (row.source.as_str(), row.reason_code.as_deref()?) {
        ("queue_overflow_notice", "queue_overflow.evict") => "대기열 가득 참",
        ("retained_input_notice", "refused.readiness_unproven")
        | ("lifecycle_notifier", "intake.forward_exhausted") => "전달 실패",
        ("retained_input_notice", "retained.unconfirmed") => "전달 상태",
        ("retained_input_notice", "pending.unproven") => "입력 보관",
        ("retained_input_notice", "provider.exit") => INTERRUPTED_TITLE,
        ("lifecycle_notifier", "external.unavailable" | "external.waiting") => "연결 대기",
        ("lifecycle_notifier", "external.unbound") => "연결 해제",
        ("routing_transition", "routing.to_peer" | "routing.to_home") => "처리 컴퓨터 변경",
        ("system", "remote_agent.registration_failed") => "접수 실패",
        ("system", "remote_agent.timeout") => "답변 기한 만료",
        ("system", "remote_agent.delivery_unknown") => UNCONFIRMED_TITLE,
        ("lifecycle_notifier", "lifecycle.session_resume_failed") => NEW_CHAT_TITLE,
        ("tui_o_alarm", code) if origin? == row.target.strip_prefix("channel:")? => {
            match code.strip_prefix("tui_o.writer_alarm.")? {
                kind if !crate::services::tui_o::alarm::user_alarm(kind) => return None,
                "missed_output" => "답변 게시 실패",
                _ => "답변 게시 중단",
            }
        }
        ("system", "project_done") => "프로젝트 완료",
        ("routine-runtime", "routine_paused" | "routine_paused_stale") => {
            return Some((routine("예약 작업 멈춤"), body));
        }
        ("routine-runtime", "routine_run_attention" | "routine_consecutive_failures") => {
            let header = body.strip_prefix("### ").and_then(|s| s.split_once('\n'));
            let name = header
                .map(|(name, _)| name.trim())
                .filter(|s| !s.is_empty());
            let body = header.map_or(body, |(_, text)| text);
            return Some((routine(name.unwrap_or("예약 작업 확인")), body));
        }
        ("lifecycle_notifier", "effort.restart_interrupted") => "설정 적용 중",
        _ => return None,
    };
    Some((title.to_owned(), body))
}

pub(super) async fn deliver(
    registry: &HealthRegistry,
    pg_pool: &PgPool,
    row: &PendingMessageOutboxRow,
) -> (String, String) {
    let event = match event::begin_post(pg_pool, row.id).await {
        Ok(Step::Post(event)) => event,
        Ok(Step::Sent(message_id)) => return sent(&message_id),
        Ok(Step::Uncertain) => {
            return (
                UNRESOLVED.into(),
                "routing notice may already be visible; not reposting".into(),
            );
        }
        Ok(Step::Unowned) => {
            return (
                UNRESOLVED.into(),
                "routing notice has no owner pointer".into(),
            );
        }
        Err(error) => return ("503 Service Unavailable".into(), error.to_string()),
    };
    let Some(channel) = event
        .target
        .strip_prefix("channel:")
        .and_then(|id| id.parse::<u64>().ok())
        .filter(|id| *id != 0)
    else {
        return (
            UNRESOLVED.into(),
            "routing notice target is not a channel".into(),
        );
    };
    let nonce = event.nonce.clone();
    let content =
        crate::domain::outbound::alert_origin::prepend_operational_alert_origin(&event.content);
    use crate::services::chat::outbound::send_gate::post_routing_notice;
    let (title, _) = notice(row).unzip();
    let title = title.as_deref();
    let message_id =
        match post_routing_notice(registry, channel, &content, &event.bot, &nonce, title).await {
            Ok(message_id) => message_id,
            Err((status, error)) => return (status.into(), error),
        };
    match event::record_sent(pg_pool, row.id, &event.nonce, &message_id).await {
        Ok(true) => sent(&message_id),
        Ok(false) => (
            "503 Service Unavailable".into(),
            "routing notice cursor was not posting".into(),
        ),
        Err(error) => ("503 Service Unavailable".into(), error.to_string()),
    }
}

fn retryable(error: impl ToString) -> (&'static str, String) {
    ("503 Service Unavailable", error.to_string())
}

pub(in crate::server) async fn checkpoint(
    pool: &PgPool,
    row: &PendingMessageOutboxRow,
    index: usize,
    receipt: Option<&str>,
) -> Result<(), (&'static str, String)> {
    sqlx::query(
        "UPDATE remote_agent_delivery_batches SET
           started_at=CASE WHEN $5 IS NULL THEN clock_timestamp() END,
           confirmed=CASE WHEN $5 IS NULL THEN confirmed ELSE array_append(confirmed,$5) END,
           confirmed_at=CASE WHEN $5 IS NULL THEN confirmed_at ELSE clock_timestamp() END
         WHERE outbox_id=$1 AND cardinality(confirmed)=$4 AND (started_at IS NULL)=($5::text IS NULL)
           AND EXISTS (SELECT 1 FROM message_outbox WHERE id=$1 AND status='processing'
             AND claim_owner=$2 AND claimed_at=$3 FOR UPDATE)
         RETURNING outbox_id",
    )
    .bind(row.id)
    .bind(&row.claim_owner)
    .bind(row.claimed_at)
    .bind(index as i32)
    .bind(receipt)
    .fetch_one(pool)
    .await
    .map_err(retryable)?;
    Ok(())
}

async fn pull_line(
    pool: &PgPool,
    row: &PendingMessageOutboxRow,
    display: &adk_runtime::services::remote_agent_mailbox::PullDisplay,
    http: std::sync::Arc<poise::serenity_prelude::Http>,
) -> Result<(), (&'static str, String)> {
    use crate::services::chat::outbound::{ports, send_gate};
    use adk_runtime::services::remote_agent_mailbox::{
        PICKED_UP, PULL_RECEIPT, destination, remember_pull_receipt,
    };
    let Some((receipt, text)) = display.receipt.as_ref() else {
        return Ok(());
    };
    let Some(owner) = destination(pool, *receipt, text).await.map_err(retryable)? else {
        return Ok(());
    };
    if (owner.channel, owner.guild, owner.bot) != (display.channel, display.guild, display.bot)
        || owner.request_id != Some(display.request_id)
        || owner.publication.is_some()
        || owner.confirmed.len() > 1
    {
        return Err((
            "422 Unprocessable Entity",
            "mailbox receipt destination mismatch".into(),
        ));
    }
    let nonce = format!("{}0", owner.nonce);
    let content = crate::domain::outbound::alert_origin::mailbox_content(text, &nonce);
    if display.state == "registered" {
        if row.id == *receipt
            && row.reason_code.as_deref() == Some(PULL_RECEIPT)
            && owner.confirmed.is_empty()
        {
            if owner.started.is_none() {
                checkpoint(pool, row, 0, None).await?;
            }
            let message = send_gate::mailbox_receipt(
                http,
                (display.channel, display.bot),
                &content,
                &nonce,
                owner.started,
                None,
                Some(display.origin),
            )
            .await?;
            checkpoint(pool, row, 0, Some(&message)).await?;
        }
        return Ok(());
    }
    let message = if let Some(message) = owner.confirmed.first() {
        message.clone()
    } else if let Some(started) = owner.started {
        let Ok(message) = send_gate::mailbox_seen_receipt(
            &http,
            (display.channel, display.bot),
            &content,
            &nonce,
            started,
        )
        .await
        else {
            return Ok(());
        };
        remember_pull_receipt(pool, display.request_id, *receipt, &message)
            .await
            .map_err(retryable)?;
        message
    } else {
        return Ok(());
    };
    let Some(message) = message
        .parse::<u64>()
        .ok()
        .filter(|id| *id != 0 && *id != display.origin)
    else {
        return Ok(());
    };
    let (channel, message) = (display.channel.into(), message.into());
    if display.state == "progress" {
        let changed = crate::domain::outbound::alert_origin::mailbox_content(PICKED_UP, &nonce);
        let _ = ports::revise_post(http, channel, message, &changed).await;
    } else {
        let _ = ports::discard_post(http, channel, message).await;
    }
    Ok(())
}

async fn refresh_pull_display(
    registry: &HealthRegistry,
    pool: &PgPool,
    row: &PendingMessageOutboxRow,
    owner: &adk_runtime::services::remote_agent_mailbox::Destination,
) -> Result<bool, (&'static str, String)> {
    use crate::services::chat::{
        marks::{TurnViewState, reaction_set::apply_remote_mailbox_mark},
        outbound::{bot_http, send_gate},
    };
    use adk_runtime::services::remote_agent_mailbox::{finish_pull_display, lock_pull_display};
    let Some((tx, display)) = lock_pull_display(pool, row.id).await.map_err(retryable)? else {
        return Ok(false);
    };
    let result = async {
        let target = (display.channel, display.guild, display.bot);
        let Some(binding) = crate::config::remote_agents::binding(display.channel)
            .filter(|by| by.service == display.service)
        else {
            return Err((
                "422 Unprocessable Entity",
                "mailbox display no longer bound".into(),
            ));
        };
        if (owner.channel, owner.guild, owner.bot) != target
            || owner.request_id != Some(display.request_id)
            || owner.publication.is_some()
            || bot_http::clients(registry)
                .reply_bot_identity(binding.reply_bot.as_deref())
                .await
                .map_err(retryable)?
                != Some(display.bot)
        {
            return Err((
                "422 Unprocessable Entity",
                "mailbox display bot mismatch".into(),
            ));
        }
        let http = send_gate::resolve_original_bot_http(registry, target, true).await?;
        let state = match display.state.as_str() {
            "registered" => TurnViewState::Queued,
            "progress" => TurnViewState::Pending,
            "final" => TurnViewState::Completed,
            _ => TurnViewState::Failed,
        };
        let mark =
            apply_remote_mailbox_mark(&http, display.channel.into(), display.origin.into(), state);
        let line = pull_line(pool, row, &display, http.clone());
        let (_, line) = tokio::join!(mark, line);
        line
    };
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), result)
        .await
        .map_err(retryable);
    finish_pull_display(tx).await.map_err(retryable)?;
    result??;
    Ok(true)
}

pub(super) async fn deliver_owned(
    registry: &HealthRegistry,
    pool: &PgPool,
    row: &PendingMessageOutboxRow,
) -> Result<(String, String), (&'static str, String)> {
    use crate::services::chat::outbound::send_gate;
    use adk_runtime::services::remote_agent_mailbox::{Error, destination};
    let refused = |reason: &str| ("422 Unprocessable Entity", reason.to_owned());
    let mut owner = match destination(pool, row.id, &row.content).await {
        Ok(Some(owner)) => owner,
        Ok(None) => return Err(refused("missing mailbox owner")),
        Err(Error::Conflict) => return Err(refused("mailbox content mismatch")),
        Err(error) => return Err(retryable(error)),
    };
    if row.target != format!("channel:{}", owner.channel) || row.bot != owner.bot.to_string() {
        return Err(refused("mailbox destination mismatch"));
    }
    let status_only = matches!(
        row.reason_code.as_deref(),
        Some(
            adk_runtime::services::remote_agent_mailbox::PULL_RECEIPT
                | adk_runtime::services::remote_agent_mailbox::PULL_PROGRESS
        )
    );
    let display = if owner.publication.is_some() {
        Ok(false)
    } else {
        refresh_pull_display(registry, pool, row, &owner).await
    };
    if status_only {
        return match display {
            Ok(true) => Ok(("200 OK".into(), r#"{"ok":true}"#.into())),
            Ok(false) => Err(refused("missing pull mailbox display")),
            Err(error) => Err(error),
        };
    }
    if display.is_err() {
        tracing::warn!("remote mailbox status display unavailable");
    }
    let target = (owner.channel, owner.guild, owner.bot);
    let recipient = (owner.channel, owner.bot);
    if let Some(scope) = &owner.publication {
        use crate::config::remote_agents::{binding, publication};
        if publication(scope).map(|p| (p.channel_id, p.guild_id, p.reply_bot_user_id))
            != Some(target)
        {
            return Err(refused("publication destination mismatch"));
        }
        let name = binding(owner.channel).and_then(|b| b.reply_bot.as_deref());
        if crate::services::chat::outbound::bot_http::clients(registry)
            .reply_bot_identity(name)
            .await
            .map_err(retryable)?
            != Some(owner.bot)
        {
            return Err(refused("publication bot identity mismatch"));
        }
    }
    let parts = crate::domain::message_split::mailbox_parts(&row.content);
    let (title, _) = notice(row).unzip();
    let title = title.as_deref().filter(|_| parts.len() == 1);
    for (index, part) in parts.into_iter().enumerate().skip(owner.confirmed.len()) {
        let http =
            send_gate::resolve_original_bot_http(registry, target, owner.publication.is_some())
                .await?;
        let nonce = format!("{}{index}", owner.nonce);
        let content = crate::domain::outbound::alert_origin::mailbox_content(part, &nonce);
        let started = owner.started.take();
        if started.is_none() {
            checkpoint(pool, row, index, None).await?;
        }
        let message = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            send_gate::mailbox_receipt(http, recipient, &content, &nonce, started, title, None),
        )
        .await
        .map_err(retryable)??;
        checkpoint(pool, row, index, Some(&message)).await?;
        owner.confirmed.push(message);
    }
    owner
        .confirmed
        .last()
        .map(|id| sent(id))
        .ok_or_else(|| refused("empty batch"))
}

fn sent(message_id: &str) -> (String, String) {
    (
        "200 OK".into(),
        serde_json::json!({"ok": true, "message_id": message_id}).to_string(),
    )
}

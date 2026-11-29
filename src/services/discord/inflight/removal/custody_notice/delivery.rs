use super::{
    INPUT_NOT_SENT_WARNING, Notice, NoticeKind, episode_markers, needs_notice, notice_or_warn,
    owner, read_episode_marker,
};
use crate::services::discord::{ProviderKind, runtime_store};
use crate::services::maintenance::runtime_retention;
use crate::services::message_outbox::{
    OutboxEnqueueError, OutboxMessage, dedupe_key_for_message,
    enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx,
};
use crate::services::message_outbox_circuit_authority::{
    DeliveryFenceOutcome, fence_claimed_delivery,
};
use chrono::{DateTime, Utc};
use sqlx::{PgPool, Postgres, Transaction};
use std::fs;
use std::path::Path;

pub(super) enum Verdict {
    Ready(i64),
    Ineligible,
    Unresolved,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WarningKind {
    Input,
    Output,
}

enum Action {
    Keep,
    Replace,
    Cancel,
    Unresolved,
}

fn notice_action(notice: &Notice, wanted: bool, warning: &str, already_verified: bool) -> Action {
    let previous = if warning == INPUT_NOT_SENT_WARNING {
        WarningKind::Input
    } else if warning == NoticeKind::BootOutput.warning() || warning == NoticeKind::Output.warning()
    {
        WarningKind::Output
    } else {
        return Action::Unresolved;
    };
    if wanted {
        let wants_input = matches!(notice.kind, Some(NoticeKind::InputNotSent { .. }));
        // A marker alone cannot replace input or validate an existing legacy output notice.
        if !wants_input
            && !notice.output_identified
            && (previous == WarningKind::Input || !already_verified)
        {
            return Action::Unresolved;
        }
        return if wants_input != (previous == WarningKind::Input) {
            Action::Replace
        } else {
            Action::Keep
        };
    }
    if notice.kind.is_some() || notice.input_executed || previous == WarningKind::Output {
        Action::Cancel
    } else {
        Action::Unresolved
    }
}

fn notice_key(target: &str, session: &str) -> Option<String> {
    dedupe_key_for_message(target, "", Some("boot_custody.notice"), Some(session))
}

async fn lock_notice(
    tx: &mut Transaction<'_, Postgres>,
    notice: &Notice,
) -> Result<Option<(i64, String, bool, bool)>, sqlx::Error> {
    // A processing row whose current lease passed the fence may already be sending.
    sqlx::query_as(
        "SELECT id, split_part(content, chr(10), 1), custody_notice_validated,
                status IN ('held','pending') OR (status='processing' AND
                  (delivery_fence_checked_at IS NULL OR claimed_at IS NULL
                    OR delivery_fence_checked_at < claimed_at))
           FROM message_outbox
          WHERE dedupe_key=$1 AND target=$2 AND session_key=$3
            AND source='boot_custody_notice' AND reason_code='boot_custody.notice'
            AND status NOT IN ('failed','cancelled')
          FOR UPDATE",
    )
    .bind(notice_key(&notice.target, &notice.session))
    .bind(&notice.target)
    .bind(&notice.session)
    .fetch_optional(&mut **tx)
    .await
}

async fn enqueue_notice(
    tx: &mut Transaction<'_, Postgres>,
    notice: &Notice,
) -> Result<i64, OutboxEnqueueError> {
    let id = enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx(
        tx,
        OutboxMessage {
            target: &notice.target,
            content: &notice.text,
            bot: &notice.bot,
            source: "boot_custody_notice",
            reason_code: Some("boot_custody.notice"),
            session_key: Some(&notice.session),
        },
    )
    .await?;
    if matches!(notice.kind, Some(NoticeKind::InputNotSent { .. })) {
        owner::stamp(tx, id).await?;
    }
    Ok(id)
}

pub(super) async fn reconcile(
    pool: &PgPool,
    notice: &Notice,
    claimed_id: Option<i64>,
) -> Result<Verdict, OutboxEnqueueError> {
    let wanted = needs_notice(pool, notice).await;
    let mut tx = pool.begin().await?;
    let mut active = lock_notice(&mut tx, notice).await?;
    let registered = if active.is_none() && wanted && claimed_id.is_none() {
        let id = enqueue_notice(&mut tx, notice).await?;
        active = lock_notice(&mut tx, notice).await?;
        Some(id)
    } else {
        None
    };
    let Some((id, warning, verified, editable)) = active else {
        return Ok(Verdict::Ineligible);
    };
    if claimed_id.is_some_and(|claimed| claimed != id) {
        return Ok(Verdict::Ineligible);
    }
    if !editable {
        return Ok(if verified && wanted {
            Verdict::Ready(id)
        } else {
            Verdict::Unresolved
        });
    }
    let action = notice_action(notice, wanted, &warning, verified || registered == Some(id));
    let id = match action {
        Action::Unresolved => return Ok(Verdict::Unresolved),
        Action::Keep => id,
        Action::Cancel | Action::Replace => {
            sqlx::query(
                "UPDATE message_outbox
                    SET status='cancelled', cancelled_at=NOW(),
                        cancel_reason='boot_custody_notice_obsolete',
                        dedupe_key=NULL, dedupe_expires_at=NULL, claimed_at=NULL,
                        claim_owner=NULL, next_attempt_at=NULL
                  WHERE id=$1",
            )
            .bind(id)
            .execute(&mut *tx)
            .await?;
            if matches!(action, Action::Cancel) {
                tx.commit().await?;
                return Ok(Verdict::Ineligible);
            }
            enqueue_notice(&mut tx, notice).await?
        }
    };
    // A kept input notice names this host, the one that just judged it, as its owner.
    sqlx::query(
        "UPDATE message_outbox
            SET custody_notice_validated=TRUE,
                status=CASE WHEN status='held' THEN 'pending' ELSE status END,
                dedupe_expires_at=NULL,
                custody_notice_owner=CASE WHEN $2 AND FALSE THEN $3 ELSE custody_notice_owner END
          WHERE id=$1",
    )
    .bind(id)
    .bind(matches!(notice.kind, Some(NoticeKind::InputNotSent { .. })))
    .bind(owner::custody_notice_owner())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Verdict::Ready(id))
}

pub(crate) async fn fence_custody_notice(
    pool: &PgPool,
    id: i64,
    target: &str,
    session: &str,
    lease: (&str, DateTime<Utc>),
) -> Result<DeliveryFenceOutcome, sqlx::Error> {
    let notice = if let Some(root) = runtime_store::runtime_root() {
        let (target, session) = (target.to_owned(), session.to_owned());
        tokio::task::spawn_blocking(move || {
            let mut notice = find_notice(&root, &target, &session)?;
            super::input_evidence::drop_delivered_input(&mut notice, &root, &mut None);
            Some(notice)
        })
        .await
        .map_err(|error| sqlx::Error::Protocol(error.to_string()))?
    } else {
        None
    };
    let verdict = match notice {
        Some(notice) => reconcile(pool, &notice, Some(id))
            .await
            .map_err(|error| match error {
                OutboxEnqueueError::Database(error) => error,
                other => sqlx::Error::Protocol(other.to_string()),
            })?,
        None => Verdict::Unresolved,
    };
    let allowed = match verdict {
        Verdict::Ready(approved_id) => approved_id == id,
        Verdict::Ineligible => false,
        Verdict::Unresolved => validate_shared_claim(pool, id, target, session, lease).await?,
    };
    if allowed {
        fence_claimed_delivery(pool, id, lease.0, lease.1).await
    } else {
        Ok(DeliveryFenceOutcome::Fenced)
    }
}

async fn validate_shared_claim(
    pool: &PgPool,
    id: i64,
    target: &str,
    session: &str,
    lease: (&str, DateTime<Utc>),
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let claimed: Option<(bool, bool)> = sqlx::query_as(
        "SELECT custody_notice_validated, split_part(content, chr(10), 1) = $7
           FROM message_outbox
          WHERE id=$1 AND target=$2 AND session_key=$3 AND dedupe_key=$4
            AND source='boot_custody_notice' AND reason_code='boot_custody.notice'
            AND status='processing' AND claim_owner=$5 AND claimed_at=$6
          FOR UPDATE",
    )
    .bind(id)
    .bind(target)
    .bind(session)
    .bind(notice_key(target, session))
    .bind(lease.0)
    .bind(lease.1)
    .bind(INPUT_NOT_SENT_WARNING)
    .fetch_optional(&mut *tx)
    .await?;
    // Shared validation never sends an input notice: only its owner's local verdict does.
    let allowed = claimed == Some((true, false));
    if claimed.is_some() && !allowed {
        // Another host's input notice goes back to it; the rest wait under the held-row GC,
        // measured from the original enqueue.
        sqlx::query(
            "UPDATE message_outbox
                SET status=CASE WHEN custody_notice_owner IS NOT NULL
                                 AND custody_notice_owner IS DISTINCT FROM $3
                                THEN 'pending' ELSE 'held' END,
                    dedupe_expires_at=CASE WHEN custody_notice_owner IS NOT NULL
                                            AND custody_notice_owner IS DISTINCT FROM $3
                                           THEN NULL
                                           ELSE created_at + ($2::bigint * INTERVAL '1 second') END,
                    claim_owner=NULL, claimed_at=NULL, next_attempt_at=NULL
              WHERE id=$1 AND (delivery_fence_checked_at IS NULL
                              OR delivery_fence_checked_at < claimed_at)",
        )
        .bind(id)
        .bind(runtime_retention::RETENTION.as_secs() as i64)
        .bind(owner::custody_notice_owner())
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(allowed)
}

fn find_notice(root: &Path, target: &str, session: &str) -> Option<Notice> {
    let channel: u64 = target.strip_prefix("channel:")?.parse().ok()?;
    let (provider, turn) = session.strip_prefix("boot_custody/")?.split_once('/')?;
    let provider = ProviderKind::from_str(provider)?;
    let custody = root.join("discord_custody");
    let regular_dir = |path: &Path| fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir());
    if !regular_dir(&custody) {
        return None;
    }
    let custody = custody.join(provider.as_str());
    if !regular_dir(&custody) {
        return None;
    }
    let matching = |dir: &Path, marker: &serde_json::Value| {
        if marker["episode"]["channel_id"] != channel {
            return None;
        }
        notice_or_warn(dir, &provider, marker)
            .filter(|notice| notice.target == target && notice.session == session)
    };
    if turn.len() == 64 && turn.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        let dir = custody.join(turn);
        if regular_dir(&dir)
            && let Ok(marker) = read_episode_marker(&dir)
            && let Some(notice) = matching(&dir, &marker)
        {
            return Some(notice);
        }
    }
    episode_markers(&custody, &provider)
        .into_iter()
        .find_map(|(dir, marker)| matching(&dir, &marker))
}

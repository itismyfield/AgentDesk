use super::{
    INPUT_NOT_SENT_WARNING, Notice, NoticeKind, episode_markers, needs_notice, notice_or_warn,
    output_replay, read_episode_marker,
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
    ReplayPending,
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

struct LocalCustody {
    notice: Option<Notice>,
    input_absent: bool,
    _guard: fs::File,
}

fn notice_action(notice: &Notice, wanted: bool, warning: &str, already_verified: bool) -> Action {
    let previous = if warning == INPUT_NOT_SENT_WARNING {
        WarningKind::Input
    } else if warning == "⚠️ 재시작으로 이 턴 출력 일부가 전달되지 않았을 수 있음."
        || warning == NoticeKind::Output.warning()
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
    if notice.kind.is_none() && notice.input_executed {
        return match previous {
            WarningKind::Input => Action::Cancel,
            WarningKind::Output => Action::Unresolved,
        };
    }
    if notice.kind.is_some() || previous == WarningKind::Output {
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
    enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx(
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
    .await
}

pub(super) async fn reconcile(
    pool: &PgPool,
    notice: &Notice,
    claimed_id: Option<i64>,
) -> Result<Verdict, OutboxEnqueueError> {
    let mut wanted = needs_notice(pool, notice).await;
    if wanted && matches!(notice.kind, Some(NoticeKind::BootOutput)) {
        match output_replay::observe(notice).await {
            output_replay::Verdict::Pending => return Ok(Verdict::ReplayPending),
            output_replay::Verdict::Posted => wanted = false,
            output_replay::Verdict::Unsettled => {}
        }
    }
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
    sqlx::query(
        "UPDATE message_outbox
            SET custody_notice_validated=TRUE,
                status=CASE WHEN status='held' THEN 'pending' ELSE status END,
                dedupe_expires_at=NULL
          WHERE id=$1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Verdict::Ready(id))
}

pub async fn fence_custody_notice(
    pool: &PgPool,
    id: i64,
    target: &str,
    session: &str,
    lease: (&str, DateTime<Utc>),
) -> Result<DeliveryFenceOutcome, sqlx::Error> {
    let local = if let Some(root) = runtime_store::runtime_root() {
        let (target, session) = (target.to_owned(), session.to_owned());
        tokio::task::spawn_blocking(move || {
            let mut local = find_local_custody(&root, &target, &session)?;
            if let Some(notice) = &mut local.notice {
                super::input_evidence::drop_delivered_input(notice, &root, &mut None);
            }
            Some(local)
        })
        .await
        .map_err(|error| sqlx::Error::Protocol(error.to_string()))?
    } else {
        None
    };
    let verdict = match local.as_ref().and_then(|local| local.notice.as_ref()) {
        Some(notice) => reconcile(pool, notice, Some(id))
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
        Verdict::ReplayPending => {
            // Release exactly this claim so the normal worker applies the fence again.
            sqlx::query(
                "UPDATE message_outbox
                    SET status='pending', claim_owner=NULL, claimed_at=NULL,
                        next_attempt_at=NOW() + ($4::bigint * INTERVAL '1 second')
                  WHERE id=$1 AND status='processing' AND claim_owner=$2 AND claimed_at=$3
                    AND (delivery_fence_checked_at IS NULL OR delivery_fence_checked_at < claimed_at)",
            )
            .bind(id)
            .bind(lease.0)
            .bind(lease.1)
            .bind(output_replay::RECHECK.as_secs() as i64)
            .execute(pool)
            .await?;
            false
        }
        Verdict::Unresolved => {
            let input_absent = local.as_ref().is_some_and(|local| local.input_absent);
            validate_shared_claim(pool, id, target, session, lease, input_absent).await?
        }
    };
    drop(local);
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
    input_absent: bool,
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let Some((verified, input_notice)) = sqlx::query_as::<_, (bool, bool)>(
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
    .await?
    else {
        return Ok(false);
    };
    if input_notice && input_absent {
        sqlx::query(
            "UPDATE message_outbox
                SET status='cancelled', cancelled_at=NOW(),
                    cancel_reason='boot_custody_notice_no_local_evidence',
                    dedupe_key=NULL, dedupe_expires_at=NULL, claimed_at=NULL,
                    claim_owner=NULL, next_attempt_at=NULL
              WHERE id=$1 AND (delivery_fence_checked_at IS NULL
                              OR delivery_fence_checked_at < claimed_at)",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
    } else if !input_notice && !verified {
        // Use the existing held-row GC, measured from the original enqueue.
        sqlx::query(
            "UPDATE message_outbox
                SET status='held', claim_owner=NULL, claimed_at=NULL, next_attempt_at=NULL,
                    dedupe_expires_at=created_at + ($2::bigint * INTERVAL '1 second')
              WHERE id=$1 AND (delivery_fence_checked_at IS NULL
                              OR delivery_fence_checked_at < claimed_at)",
        )
        .bind(id)
        .bind(runtime_retention::RETENTION.as_secs() as i64)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(verified && !input_notice)
}

fn find_local_custody(root: &Path, target: &str, session: &str) -> Option<LocalCustody> {
    let channel: u64 = target.strip_prefix("channel:")?.parse().ok()?;
    let (provider, turn) = session.strip_prefix("boot_custody/")?.split_once('/')?;
    let provider = ProviderKind::from_str(provider)?;
    let custody = root.join("discord_custody").join(provider.as_str());
    // Keep the lookup and any absence-based cancellation atomic with local publication.
    let guard = super::retention::lock(&custody, true)
        .inspect_err(|error| tracing::warn!(dir = %custody.display(), %error, "custody delivery lock failed"))
        .ok()?;
    let matching = |dir: &Path, marker: &serde_json::Value| {
        if marker["episode"]["channel_id"] != channel {
            return None;
        }
        notice_or_warn(dir, &provider, marker)
            .filter(|notice| notice.target == target && notice.session == session)
    };
    // Native input episodes are anchored and their session suffix is the directory digest.
    let (notice, episode_missing) =
        if turn.len() == 64 && turn.bytes().all(|b| b.is_ascii_hexdigit()) {
            let dir = custody.join(turn);
            match fs::symlink_metadata(&dir) {
                Ok(meta) if meta.is_dir() => (
                    read_episode_marker(&dir)
                        .ok()
                        .and_then(|marker| matching(&dir, &marker)),
                    false,
                ),
                Err(error) => (None, error.kind() == std::io::ErrorKind::NotFound),
                _ => (None, false),
            }
        } else {
            (None, false)
        };
    let notice = notice.or_else(|| {
        episode_markers(&custody, &provider)
            .into_iter()
            .find_map(|(dir, marker)| matching(&dir, &marker))
    });
    Some(LocalCustody {
        input_absent: notice.is_none() && episode_missing,
        notice,
        _guard: guard,
    })
}

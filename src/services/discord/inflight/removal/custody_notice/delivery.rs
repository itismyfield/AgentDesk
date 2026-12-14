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
    let ownership = notice.output_owner();
    #[cfg(unix)]
    if ownership == Some(true) {
        let Some(row) = notice.row.as_ref() else {
            return Ok(Verdict::Unresolved);
        };
        let (Some(root), Some(provider)) = (notice.dir.ancestors().nth(3), row.provider_kind())
        else {
            return Ok(Verdict::Unresolved);
        };
        let Some(intent) = super::intent_for(&provider, row) else {
            return Ok(Verdict::Unresolved);
        };
        let gap = match output_replay::observe(notice).await {
            output_replay::Verdict::Gap => true,
            output_replay::Verdict::Posted => false,
            output_replay::Verdict::Pending => return Ok(Verdict::ReplayPending),
            output_replay::Verdict::Unsettled => return Ok(Verdict::Unresolved),
        };
        handoff_o_notice(pool, root, &provider, row, &intent, gap.then_some(true)).await?;
        return Ok(Verdict::Ineligible);
    }
    if ownership != Some(false) {
        return Ok(Verdict::Unresolved);
    }
    let mut wanted = needs_notice(pool, notice).await;
    if wanted && matches!(notice.kind, Some(NoticeKind::BootOutput)) {
        match output_replay::observe(notice).await {
            output_replay::Verdict::Pending => return Ok(Verdict::ReplayPending),
            output_replay::Verdict::Posted => wanted = false,
            output_replay::Verdict::Unsettled => {}
            #[cfg(unix)]
            output_replay::Verdict::Gap => {}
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

#[cfg(unix)]
pub(super) async fn record_o_notice(
    pool: &PgPool,
    root: &Path,
    provider: &ProviderKind,
    row: &super::InflightTurnState,
    intent: &crate::services::tui_o::store::restart_notice::Intent,
    gap: bool,
) -> Result<(), OutboxEnqueueError> {
    handoff_o_notice(pool, root, provider, row, intent, Some(gap)).await
}

#[cfg(unix)]
async fn handoff_o_notice(
    pool: &PgPool,
    root: &Path,
    provider: &ProviderKind,
    row: &super::InflightTurnState,
    intent: &crate::services::tui_o::store::restart_notice::Intent,
    reason: Option<bool>,
) -> Result<(), OutboxEnqueueError> {
    use crate::services::tui_o::store::restart_notice;
    let ready = reason
        .map(|gap| {
            let home = super::original_home(row).ok_or_else(|| {
                sqlx::Error::Protocol("original restart notice home is unproven".into())
            })?;
            Ok::<_, sqlx::Error>(restart_notice::at_home(intent, home, gap))
        })
        .transpose()?;
    let tag = provider.as_str();
    let target = format!("channel:{}", intent.channel);
    let episode = super::super::boot_custody::row_episode_key(provider, row);
    let alias = |episode: &serde_json::Value| {
        let hash = super::super::boot_custody::sha(episode.to_string().as_bytes());
        format!("boot_custody/{tag}/{hash}")
    };
    let anchored = alias(&episode);
    let nonce = format!("boot_custody/{tag}/{}", intent.turn_nonce);
    let legacy = (row.user_msg_id == 0).then(|| {
        let mut legacy = episode.clone();
        legacy["anchorless"] = serde_json::json!([row.started_at, row.turn_start_offset]);
        legacy
    });
    let legacy_alias = legacy.as_ref().map(alias);
    let custody = root.join("discord_custody").join(tag);
    let exact = |saved: &super::InflightTurnState| {
        saved.provider == row.provider
            && saved.channel_id == row.channel_id
            && saved.turn_nonce == row.turn_nonce
            && saved.born_generation == row.born_generation
            && saved.hosted_execution_nonce == row.hosted_execution_nonce
    };
    let mut proven = std::collections::BTreeSet::new();
    for (dir, marker) in episode_markers(&custody, provider) {
        let key = &marker["episode"];
        if key["channel_id"] != row.channel_id {
            continue;
        }
        if legacy.as_ref() == Some(key) && marker["tui_direct"] == true {
            if proves_legacy_anchorless_alias(&dir, &exact) {
                proven.insert(alias(key));
            }
        } else if let Some(notice) = notice_or_warn(&dir, provider, &marker)
            && notice.row.as_ref().is_some_and(exact)
        {
            proven.insert(notice.session);
        }
    }
    let mut sessions = proven.clone();
    sessions.insert(anchored.clone());
    sessions.insert(nonce);
    sessions.extend(legacy_alias.iter().cloned());
    let sessions: Vec<_> = sessions.into_iter().collect();
    let mut tx = pool.begin().await?;
    let notices = sqlx::query_as::<_, (i64, bool, String)>(
        "SELECT id, status = 'sent' OR delivery_fence_checked_at IS NOT NULL, session_key
           FROM message_outbox
          WHERE target = $1 AND session_key = ANY($2)
            AND source = 'boot_custody_notice' AND reason_code = 'boot_custody.notice'
            AND split_part(content, chr(10), 1) IN ($3, $4)
          ORDER BY id FOR UPDATE",
    )
    .bind(&target)
    .bind(sessions.as_slice())
    .bind(NoticeKind::BootOutput.warning())
    .bind(NoticeKind::Output.warning())
    .fetch_all(&mut *tx)
    .await?;
    let unproved = |session: &String| {
        (session == &anchored || legacy_alias.as_ref() == Some(session))
            && !proven.contains(session)
    };
    if notices.iter().any(|(_, _, session)| unproved(session)) {
        return Err(sqlx::Error::Protocol("old custody alias unproven".into()).into());
    }
    let blocked = notices.iter().any(|(_, exposed, _)| *exposed);
    for (id, exposed, _) in notices {
        if !exposed {
            sqlx::query(
                "UPDATE message_outbox
                    SET status='cancelled', cancelled_at=NOW(),
                        cancel_reason='boot_custody_o_handoff',
                        claimed_at=NULL, claim_owner=NULL, next_attempt_at=NULL
                  WHERE id=$1 AND status IN ('held','pending','processing')",
            )
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    let result = if blocked {
        restart_notice::suppress(root, intent)
    } else if let Some(ready) = ready {
        if !super::original_home(row).is_some_and(|home| ready.matches_home(home.as_deref())) {
            return Err(sqlx::Error::Protocol("restart notice home unavailable".into()).into());
        }
        let origin = notice_output_origin(pool, provider, row, &ready).await?;
        restart_notice::record(root, &ready.with_origin(origin))
    } else {
        Ok(())
    };
    result.map_err(|error| sqlx::Error::Protocol(error).into())
}

#[cfg(unix)]
fn proves_legacy_anchorless_alias(
    dir: &Path,
    exact: &impl Fn(&super::InflightTurnState) -> bool,
) -> bool {
    let Some(entries) = fs::read_dir(dir)
        .ok()
        .and_then(|entries| entries.collect::<Result<Vec<_>, _>>().ok())
    else {
        return false;
    };
    let mut proved = false;
    for revision in entries
        .into_iter()
        .filter(|entry| super::revision_index(&entry.file_name()).is_some())
    {
        let path = revision.path();
        if !revision.file_type().is_ok_and(|kind| kind.is_dir()) {
            return false;
        }
        let Some(manifest) = super::read_json(&path.join("manifest.json")) else {
            return false;
        };
        let Some(entries) = manifest["entries"].as_array() else {
            return false;
        };
        for item in entries.iter().filter(|item| item["kind"] == "row") {
            let row = super::custody_copy(&path, item, "-row.json")
                .and_then(|copy| serde_json::from_value::<super::InflightTurnState>(copy).ok());
            if !row
                .as_ref()
                .is_some_and(|row| row.user_msg_id == 0 && exact(row))
            {
                return false;
            }
            proved = true;
        }
    }
    proved
}

#[cfg(unix)]
async fn notice_output_origin(
    pool: &PgPool,
    provider: &ProviderKind,
    row: &super::InflightTurnState,
    intent: &crate::services::tui_o::store::restart_notice::Intent,
) -> Result<
    Option<crate::services::cluster::intake_router_hook::owner_record::output::Artifact>,
    sqlx::Error,
> {
    use crate::services::cluster::intake_router_hook::owner_record::output;
    let channel = row.channel_id.to_string();
    let managed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM intake_outbox WHERE provider=$1 AND channel_id=$2 AND routing_receipt_id IS NOT NULL)",
    ).bind(provider.as_str()).bind(&channel).fetch_one(pool).await?;
    if !managed {
        return Ok(None);
    }
    let origins: Vec<output::Origin> = sqlx::query_as(
        "SELECT d.id AS delivery, d.provider, d.channel_id AS channel,
                d.owner_instance_id AS executor, d.owner_generation AS generation,
                r.id AS receipt, r.replay_episode_nonce AS nonce, r.replay_owner_incarnation AS incarnation,
                r.replay_preserved #> '{projection,binding}' AS binding
           FROM intake_outbox d JOIN intake_outbox r ON r.id=d.routing_receipt_id
          WHERE d.provider=$1 AND d.channel_id=$2 AND (d.user_msg_id=$3 OR $3=ANY(r.replay_source_message_ids))
            AND ($4::bigint IS NULL OR d.id=$4) AND r.replay_episode_nonce=$5
            AND r.replay_preserved #>> '{projection,binding,execution_nonce}'=$6
            AND r.replay_disposition IN ('started_unclassified','classified_normal')",
    ).bind(provider.as_str()).bind(&channel).bind(row.user_msg_id.to_string())
        .bind(row.intake_outbox_id()).bind(&intent.turn_nonce).bind(row.hosted_execution_nonce.as_deref())
        .fetch_all(pool).await?;
    let [origin] = origins.as_slice() else {
        return Err(sqlx::Error::Protocol(
            "restart notice output origin unproved".into(),
        ));
    };
    Ok(Some(origin.seal(intent.body())))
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
    let legacy = legacy_claim_policy(target, session);
    let allowed = match verdict {
        Verdict::Ready(approved_id) => {
            let input = local
                .as_ref()
                .and_then(|local| local.notice.as_ref())
                .is_some_and(|notice| matches!(notice.kind, Some(NoticeKind::InputNotSent { .. })));
            if !input && legacy.is_none() {
                retry_claim(pool, id, lease).await?;
            }
            approved_id == id && (input || legacy == Some(true))
        }
        Verdict::Ineligible => false,
        Verdict::ReplayPending => {
            retry_claim(pool, id, lease).await?;
            false
        }
        Verdict::Unresolved => {
            let input_absent = local.as_ref().is_some_and(|local| local.input_absent);
            validate_shared_claim(pool, id, target, session, lease, input_absent, legacy).await?
        }
    };
    drop(local);
    if allowed {
        fence_claimed_delivery(pool, id, lease.0, lease.1).await
    } else {
        Ok(DeliveryFenceOutcome::Fenced)
    }
}

fn legacy_claim_policy(target: &str, session: &str) -> Option<bool> {
    target
        .strip_prefix("channel:")
        .and_then(|channel| channel.parse().ok())
        .zip(
            session
                .strip_prefix("boot_custody/")
                .and_then(|rest| rest.split_once('/')),
        )
        .and_then(|(channel, (provider, _))| {
            let provider = ProviderKind::from_str(provider)?;
            if matches!(provider, ProviderKind::Claude | ProviderKind::Codex)
                && !crate::services::tui_o::cutover::with_boot_channels(|boot| boot.is_some())
            {
                return None;
            }
            super::output_owner(&provider, channel, None).map(|owned| !owned)
        })
}

async fn retry_claim(
    pool: &PgPool,
    id: i64,
    lease: (&str, DateTime<Utc>),
) -> Result<(), sqlx::Error> {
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
    Ok(())
}

async fn validate_shared_claim(
    pool: &PgPool,
    id: i64,
    target: &str,
    session: &str,
    lease: (&str, DateTime<Utc>),
    input_absent: bool,
    legacy: Option<bool>,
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
    } else if !input_notice && legacy.is_some_and(|legacy| !verified || !legacy) {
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
    if !input_notice && legacy.is_none() {
        retry_claim(pool, id, lease).await?;
    }
    Ok(verified && !input_notice && legacy == Some(true))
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

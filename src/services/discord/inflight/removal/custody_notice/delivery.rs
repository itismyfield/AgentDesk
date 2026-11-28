use super::{
    Notice, NoticeKind, episode_markers, needs_notice, notice_or_warn, read_episode_marker,
};
use crate::services::discord::{ProviderKind, runtime_store};
use crate::services::message_outbox::dedupe_key_for_message;
use sqlx::PgPool;
use std::fs;
use std::path::Path;

pub(super) async fn cancel_obsolete(
    pool: &PgPool,
    notice: &Notice,
    wanted: bool,
    claimed_id: Option<i64>,
) -> Result<bool, sqlx::Error> {
    let output_only = match notice.kind {
        Some(NoticeKind::InputNotSent { .. }) => wanted,
        Some(_) if wanted => return Ok(false),
        Some(_) => false,
        None => !notice.input_executed,
    };
    let key = dedupe_key_for_message(
        &notice.target,
        "",
        Some("boot_custody.notice"),
        Some(&notice.session),
    );
    // A processing row whose current lease passed the fence may already be sending.
    let changed = sqlx::query(
        "UPDATE message_outbox
         SET status='cancelled', cancelled_at=NOW(), cancel_reason='boot_custody_notice_obsolete',
             dedupe_key=NULL, dedupe_expires_at=NULL, claimed_at=NULL, claim_owner=NULL,
             next_attempt_at=NULL
         WHERE dedupe_key=$1 AND target=$2 AND session_key=$3
           AND source='boot_custody_notice' AND reason_code='boot_custody.notice'
           AND (status='pending' OR (status='processing' AND
             (delivery_fence_checked_at IS NULL OR claimed_at IS NULL
               OR delivery_fence_checked_at < claimed_at)))
           AND (NOT $4 OR split_part(content, chr(10), 1) = ANY($5))
           AND ($6::bigint IS NULL OR id=$6)",
    )
    .bind(key)
    .bind(&notice.target)
    .bind(&notice.session)
    .bind(output_only)
    .bind(vec![
        NoticeKind::BootOutput.warning(),
        NoticeKind::Output.warning(),
    ])
    .bind(claimed_id)
    .execute(pool)
    .await?;
    Ok(changed.rows_affected() != 0)
}

pub(crate) async fn fence_custody_notice(
    pool: &PgPool,
    id: i64,
    target: &str,
    session: &str,
) -> Result<bool, sqlx::Error> {
    let Some(root) = runtime_store::runtime_root() else {
        return Ok(false);
    };
    let (target, session) = (target.to_owned(), session.to_owned());
    let notice = tokio::task::spawn_blocking(move || find_notice(&root, &target, &session))
        .await
        .map_err(|error| sqlx::Error::Protocol(error.to_string()))?;
    let Some(notice) = notice else {
        return Ok(false);
    };
    let wanted = needs_notice(pool, &notice).await;
    cancel_obsolete(pool, &notice, wanted, Some(id)).await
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

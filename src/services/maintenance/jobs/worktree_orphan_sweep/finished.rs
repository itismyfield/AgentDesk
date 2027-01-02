use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::trees::{
    SweepReport, child_directories, has_live_host_owner, infer_repo_root_from_worktree,
    run_blocking_filesystem,
};
use crate::db::message_outbox::send_once;
use crate::db::projects::events::{Place, record};
use crate::domain::bot_role::UtilityBotRole;
use crate::domain::outbound::outbox::{CardNotice, OutboxMessage};
use crate::services::git::worktree_cleanup::record_preserved;
use crate::services::git::{KeptUntil, ManagedWorktreeCleanup, cleanup_managed_worktree};
use crate::services::project_engine::{
    ACTOR,
    agent::parent_of,
    decision::asker,
    tell::{page, place},
    work::shown_title,
};

fn item_of(tree: &Path) -> Option<Uuid> {
    let name = tree.file_name()?.to_str()?.strip_prefix("project-")?;
    let (uid, rest) = name.split_at_checked(36)?;
    (rest.is_empty() || rest.starts_with("-review-"))
        .then(|| uid.parse().ok())
        .flatten()
}

pub(super) async fn sweep(
    pool: &PgPool,
    root: &Path,
    live: &HashSet<String>,
    report: &mut SweepReport,
) -> Result<HashSet<String>> {
    let places: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT evidence->>'worktree_dir' FROM stage_runs
         WHERE evidence->>'worktree_dir' IS NOT NULL",
    )
    .fetch_all(pool)
    .await?;
    let roots: HashSet<_> = places
        .into_iter()
        .map(PathBuf::from)
        .chain([root.to_path_buf()])
        .collect();
    let found = run_blocking_filesystem(move || {
        let mut found = BTreeMap::<Uuid, Vec<PathBuf>>::new();
        for repo in roots.iter().flat_map(|root| child_directories(root)) {
            for tree in child_directories(&repo) {
                if let Some(uid) = item_of(&tree) {
                    found.entry(uid).or_default().push(tree);
                }
            }
        }
        found
    })
    .await?;
    let uids: Vec<_> = found.keys().copied().collect();
    let known: HashSet<Uuid> =
        sqlx::query_scalar("SELECT uid FROM project_items WHERE uid = ANY($1)")
            .bind(&uids)
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect();
    let mut kept = HashSet::new();
    for (uid, trees) in found {
        if !known.contains(&uid) {
            continue;
        }
        if let Err(error) = clear(pool, uid, &trees, live, report).await {
            tracing::warn!(item = %uid, %error, "finished project worktree not cleared");
            report.errors += 1;
        }
        let paths = trees.iter().map(|tree| tree.to_string_lossy().into_owned());
        kept.extend(paths);
    }
    Ok(kept)
}

async fn clear(
    pool: &PgPool,
    uid: Uuid,
    trees: &[PathBuf],
    live: &HashSet<String>,
    report: &mut SweepReport,
) -> Result<()> {
    let mut tx = pool.begin().await?;
    let project: Option<String> = sqlx::query_scalar(
        "SELECT i.project_id FROM project_items i
         WHERE i.uid = $1 AND i.status IN ('done', 'cancelled')
           AND NOT EXISTS (SELECT FROM stage_runs r WHERE r.item_uid = i.uid AND r.state <> 'settled')
           AND NOT EXISTS (SELECT FROM stage_runs r JOIN sessions s
               ON r.evidence->>'thread_id' = COALESCE(NULLIF(s.thread_channel_id, ''), s.channel_id)
               WHERE r.item_uid = i.uid AND s.status NOT IN ('disconnected', 'aborted'))
         FOR NO KEY UPDATE OF i SKIP LOCKED",
    )
    .bind(uid)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(project) = project else {
        return Ok(());
    };
    let mut left = (false, false);
    for tree in trees {
        report.managed_scanned += 1;
        if has_live_host_owner(tree, live) {
            record_preserved(&mut report.preserved, tree, "host_owner");
            continue;
        }
        let path = tree.clone();
        let cleaned = run_blocking_filesystem(move || cleaned(&path)).await?;
        left.0 |= cleaned.skipped_dirty > 0;
        left.1 |= cleaned.skipped_unmerged > 0;
        report.managed_removed += cleaned.removed as u64;
        report.errors += cleaned.failed as u64;
        if let Some(reason) = cleaned.preserved {
            *report.preserved.entry(reason).or_default() += 1;
        }
    }
    tx.commit().await?;
    let why = match left {
        (true, _) => "커밋하지 않은 변경",
        (_, true) => "원격에 올리지 않은 커밋",
        _ => return Ok(()),
    };
    tell(pool, &project, uid, why).await
}

fn cleaned(tree: &Path) -> ManagedWorktreeCleanup {
    match infer_repo_root_from_worktree(tree) {
        Some(repo) => cleanup_managed_worktree(
            &repo.to_string_lossy(),
            &tree.to_string_lossy(),
            KeptUntil::AnyRemote,
        ),
        None => ManagedWorktreeCleanup {
            preserved: Some("git_pointer_unreadable"),
            ..Default::default()
        },
    }
}

async fn tell(pool: &PgPool, project: &str, uid: Uuid, why: &str) -> Result<()> {
    let config = crate::config::snapshot().context("live config")?;
    let mut tx = pool.begin().await?;
    let project = crate::db::projects::lock(&mut tx, project).await?;
    let untold: Option<(String, i64, String, Option<String>)> = sqlx::query_as(
        "SELECT i.title, e.seq, i.id,
                (SELECT '<#' || (n.evidence->>'thread_id') || '>' FROM stage_runs n WHERE n.item_uid = i.uid
                    AND n.evidence->>'thread_id' IS NOT NULL ORDER BY n.reserved_at DESC, n.id LIMIT 1)
         FROM project_items i
         CROSS JOIN LATERAL (SELECT COALESCE(MAX(seq) FILTER (WHERE kind = 'item_status'), 0) AS seq,
                                    COALESCE(MAX(seq) FILTER (WHERE kind = 'worktree_kept'), -1) AS told
                             FROM project_events WHERE item_uid = i.uid) e
         WHERE i.uid = $1 AND i.status IN ('done', 'cancelled') AND e.told < e.seq",
    )
    .bind(uid)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((title, seq, item, thread)) = untold else {
        return Ok(());
    };
    let (_, channel) = parent_of(pool, asker(&config, &project), None).await?;
    let at = Place {
        item: Some(uid),
        ..project.at()
    };
    record(&mut tx, at, "worktree_kept", ACTOR, json!({"why": why})).await?;
    let page = page(&config, &project.id, Some(&item));
    let card = CardNotice {
        reason: Some(format!("{why}이 있어요")),
        project: Some(project.name.clone()),
        links: place(thread.as_deref(), page).into_iter().collect(),
        ..CardNotice::new("worktree_kept", shown_title(&title))
    };
    let key = format!("project-item:{uid}:worktree-kept:{seq}");
    let message = OutboxMessage {
        target: &format!("channel:{channel}"),
        content: &card.plain(),
        bot: UtilityBotRole::Notify.alias(),
        source: "system",
        reason_code: Some("worktree_kept"),
        session_key: Some(&key),
    };
    send_once(&mut tx, message, &key, &card).await?;
    tx.commit().await?;
    Ok(())
}

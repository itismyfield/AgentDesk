//! Terminal-card and managed-worktree cleanup helpers for kanban transitions.

use anyhow::Result;
use sqlx::Row as SqlxRow;

pub(super) const TERMINAL_DISPATCH_CLEANUP_REASON: &str = "auto_cancelled_on_terminal_card";

const STALE_WORKTREE_KEYS: &[&str] = &[
    "worktree_path",
    "worktree_branch",
    "completed_worktree_path",
    "completed_branch",
];

const WORKTREE_PATH_REFERENCE_KEYS: &[&str] = &["worktree_path", "completed_worktree_path"];

pub(super) async fn sync_terminal_transition_followups_pg(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    card_id: &str,
) -> Result<usize> {
    crate::github::sync::sync_auto_queue_terminal_on_pg(tx, card_id)
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let dispatch_ids = sqlx::query_scalar::<_, String>(
        "SELECT id
         FROM task_dispatches
         WHERE kanban_card_id = $1
           AND dispatch_type IN ('review-decision', 'rework')
           AND status IN ('pending', 'dispatched')",
    )
    .bind(card_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| {
        anyhow::anyhow!("load postgres terminal follow-up dispatches {card_id}: {error}")
    })?;

    let mut cancelled = 0usize;
    for dispatch_id in dispatch_ids {
        cancelled += crate::dispatch::cancel_dispatch_and_reset_auto_queue_on_pg_tx(
            tx,
            &dispatch_id,
            Some(TERMINAL_DISPATCH_CLEANUP_REASON),
        )
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    }

    Ok(cancelled)
}

pub(super) async fn strip_stale_worktree_metadata_from_dispatches_on_pg_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    card_id: &str,
) -> Result<()> {
    let rows = sqlx::query(
        "SELECT id, context::text AS context, result::text AS result
         FROM task_dispatches
         WHERE kanban_card_id = $1",
    )
    .bind(card_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| {
        anyhow::anyhow!("load postgres dispatch cleanup rows for {card_id}: {error}")
    })?;

    for row in rows {
        let dispatch_id: String = row.try_get("id").map_err(|error| {
            anyhow::anyhow!("decode postgres dispatch id for {card_id}: {error}")
        })?;
        let context_raw: Option<String> = row.try_get("context").map_err(|error| {
            anyhow::anyhow!("decode postgres dispatch context for {dispatch_id}: {error}")
        })?;
        let result_raw: Option<String> = row.try_get("result").map_err(|error| {
            anyhow::anyhow!("decode postgres dispatch result for {dispatch_id}: {error}")
        })?;

        let new_context =
            scrub_worktree_keys_from_json(context_raw.as_deref(), STALE_WORKTREE_KEYS);
        let new_result = scrub_worktree_keys_from_json(result_raw.as_deref(), STALE_WORKTREE_KEYS);

        if new_context.is_none() && new_result.is_none() {
            continue;
        }

        let context_value: Option<String> = new_context.or(context_raw);
        let result_value: Option<String> = new_result.or(result_raw);

        sqlx::query(
            "UPDATE task_dispatches
             SET context = $1::jsonb,
                 result = $2::jsonb,
                 updated_at = NOW()
             WHERE id = $3",
        )
        .bind(context_value)
        .bind(result_value)
        .bind(&dispatch_id)
        .execute(&mut **tx)
        .await
        .map_err(|error| {
            anyhow::anyhow!("save postgres dispatch cleanup row {dispatch_id}: {error}")
        })?;
    }

    Ok(())
}

pub(super) async fn cleanup_terminal_managed_worktrees_pg(
    pg_pool: &sqlx::PgPool,
    card_id: &str,
) -> Result<crate::services::platform::shell::ManagedWorktreeCleanup> {
    let mut summary = crate::services::platform::shell::ManagedWorktreeCleanup::default();
    let repo_id: Option<String> =
        sqlx::query_scalar("SELECT repo_id FROM kanban_cards WHERE id = $1")
            .bind(card_id)
            .fetch_optional(pg_pool)
            .await
            .map_err(|error| {
                anyhow::anyhow!("load card repo for managed worktree cleanup {card_id}: {error}")
            })?
            .flatten();
    let repo_dir =
        match crate::services::platform::shell::resolve_repo_dir_for_target(repo_id.as_deref()) {
            Ok(Some(path)) => path,
            Ok(None) => return Ok(summary),
            Err(error) => {
                tracing::warn!(
                    "[kanban] managed worktree cleanup skipped for {}: {}",
                    card_id,
                    error
                );
                return Ok(summary);
            }
        };

    let rows = sqlx::query(
        "SELECT id, context::text AS context, result::text AS result
         FROM task_dispatches
         WHERE kanban_card_id = $1
           AND dispatch_type IN ('implementation', 'rework')
           AND status = 'completed'",
    )
    .bind(card_id)
    .fetch_all(pg_pool)
    .await
    .map_err(|error| {
        anyhow::anyhow!("load managed worktree cleanup dispatches {card_id}: {error}")
    })?;

    let mut seen = std::collections::HashSet::new();
    for row in rows {
        let dispatch_id: String = row.try_get("id").map_err(|error| {
            anyhow::anyhow!("decode managed worktree cleanup dispatch id for {card_id}: {error}")
        })?;
        let context_raw: Option<String> = row.try_get("context").map_err(|error| {
            anyhow::anyhow!("decode managed worktree cleanup context for {card_id}: {error}")
        })?;
        let result_raw: Option<String> = row.try_get("result").map_err(|error| {
            anyhow::anyhow!("decode managed worktree cleanup result for {card_id}: {error}")
        })?;
        let context_json = context_raw
            .as_deref()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
        let result_json = result_raw
            .as_deref()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
        let managed = context_json
            .as_ref()
            .is_some_and(|value| json_bool_field(value, "managed_worktree"));
        let cleanup_on_terminal = context_json
            .as_ref()
            .and_then(|value| json_string_field(value, "managed_worktree_cleanup"))
            .as_deref()
            .unwrap_or("terminal")
            == "terminal";
        if !managed || !cleanup_on_terminal {
            continue;
        }
        let worktree_path = context_json
            .as_ref()
            .and_then(|value| json_string_field(value, "worktree_path"))
            .or_else(|| {
                result_json
                    .as_ref()
                    .and_then(|value| json_string_field(value, "completed_worktree_path"))
            });
        let Some(worktree_path) = worktree_path else {
            continue;
        };
        if !seen.insert(worktree_path.clone()) {
            continue;
        }

        let active_refs = active_worktree_refs_pg(pg_pool, &dispatch_id, &worktree_path).await?;
        if !active_refs.is_empty() {
            tracing::warn!(
                "[kanban] terminal managed worktree cleanup for {} skipped {} because active worktree reference(s) still point at it: {}",
                card_id,
                worktree_path,
                active_refs.join(", ")
            );
            continue;
        }

        let item =
            crate::services::platform::shell::cleanup_managed_worktree(&repo_dir, &worktree_path);
        tracing::info!(
            "[kanban] terminal managed worktree cleanup result for {} path {}: removed={}, dirty={}, unmerged={}, unmanaged={}, failed={}",
            card_id,
            worktree_path,
            item.removed,
            item.skipped_dirty,
            item.skipped_unmerged,
            item.skipped_unmanaged,
            item.failed
        );
        summary.removed += item.removed;
        summary.skipped_dirty += item.skipped_dirty;
        summary.skipped_unmerged += item.skipped_unmerged;
        summary.skipped_unmanaged += item.skipped_unmanaged;
        summary.failed += item.failed;
    }

    Ok(summary)
}

async fn active_worktree_refs_pg(
    pg_pool: &sqlx::PgPool,
    cleanup_dispatch_id: &str,
    worktree_path: &str,
) -> Result<Vec<String>> {
    let rows = sqlx::query(
        "SELECT id, kanban_card_id, context::text AS context, result::text AS result
         FROM task_dispatches
         WHERE id <> $1
           AND status IN ('pending', 'dispatched')",
    )
    .bind(cleanup_dispatch_id)
    .fetch_all(pg_pool)
    .await
    .map_err(|error| {
        anyhow::anyhow!(
            "load active worktree dispatch references for {cleanup_dispatch_id}: {error}"
        )
    })?;

    let mut refs = Vec::new();
    for row in rows {
        let dispatch_id: String = row.try_get("id").map_err(|error| {
            anyhow::anyhow!("decode active worktree dispatch id for {cleanup_dispatch_id}: {error}")
        })?;
        let card_id: Option<String> = row.try_get("kanban_card_id").map_err(|error| {
            anyhow::anyhow!("decode active worktree card id for {dispatch_id}: {error}")
        })?;
        let context_raw: Option<String> = row.try_get("context").map_err(|error| {
            anyhow::anyhow!("decode active worktree context for {dispatch_id}: {error}")
        })?;
        let result_raw: Option<String> = row.try_get("result").map_err(|error| {
            anyhow::anyhow!("decode active worktree result for {dispatch_id}: {error}")
        })?;

        let context_json = context_raw
            .as_deref()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
        let result_json = result_raw
            .as_deref()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
        let context_matches = context_json
            .as_ref()
            .is_some_and(|value| json_references_worktree_path(value, worktree_path));
        let result_matches = result_json
            .as_ref()
            .is_some_and(|value| json_references_worktree_path(value, worktree_path));

        if context_matches || result_matches {
            let card_label = card_id.as_deref().unwrap_or("<null-card>");
            refs.push(format!("{card_label}/{dispatch_id}"));
        }
    }

    let rows = sqlx::query(
        "SELECT card_id, worktree_path
         FROM pr_tracking
         WHERE NULLIF(BTRIM(worktree_path), '') IS NOT NULL",
    )
    .fetch_all(pg_pool)
    .await
    .map_err(|error| {
        anyhow::anyhow!(
            "load active pr_tracking worktree references for {cleanup_dispatch_id}: {error}"
        )
    })?;

    for row in rows {
        let card_id: String = row.try_get("card_id").map_err(|error| {
            anyhow::anyhow!("decode pr_tracking card id for {cleanup_dispatch_id}: {error}")
        })?;
        let tracked_path: String = row.try_get("worktree_path").map_err(|error| {
            anyhow::anyhow!("decode pr_tracking worktree path for {card_id}: {error}")
        })?;
        if paths_match(&tracked_path, worktree_path) {
            refs.push(format!("pr_tracking/{card_id}"));
        }
    }

    Ok(refs)
}

/// Returns `Some(serialized)` when at least one of `keys` was present in the
/// parsed JSON object, with those keys removed; otherwise returns `None` to
/// signal "no rewrite needed". `None` input or non-object payloads are passed
/// through as `None` so the caller leaves the column untouched.
fn scrub_worktree_keys_from_json(raw: Option<&str>, keys: &[&str]) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    let mut value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let obj = value.as_object_mut()?;
    let mut changed = false;
    for key in keys {
        if obj.remove(*key).is_some() {
            changed = true;
        }
    }
    if !changed {
        return None;
    }
    serde_json::to_string(&value).ok()
}

fn json_string_field(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(|field| field.as_str())
        .map(str::trim)
        .filter(|field| !field.is_empty())
        .map(str::to_string)
}

fn json_bool_field(value: &serde_json::Value, key: &str) -> bool {
    value.get(key).and_then(|field| field.as_bool()) == Some(true)
}

fn json_references_worktree_path(value: &serde_json::Value, worktree_path: &str) -> bool {
    WORKTREE_PATH_REFERENCE_KEYS.iter().any(|key| {
        json_string_field(value, key)
            .as_deref()
            .is_some_and(|candidate| paths_match(candidate, worktree_path))
    })
}

fn paths_match(left: &str, right: &str) -> bool {
    let left = left.trim().trim_end_matches('/');
    let right = right.trim().trim_end_matches('/');
    if left == right {
        return true;
    }

    let left_canonical = std::fs::canonicalize(left).ok();
    let right_canonical = std::fs::canonicalize(right).ok();
    matches!(
        (left_canonical, right_canonical),
        (Some(left), Some(right)) if left == right
    )
}

#[cfg(test)]
mod scrub_worktree_keys_from_json_tests {
    use super::scrub_worktree_keys_from_json;
    use crate::kanban::transition_core::{enter_review_pg, review_work_context};
    use serde_json::{Value, json};

    #[test]
    fn returns_none_for_missing_or_empty_input() {
        assert_eq!(scrub_worktree_keys_from_json(None, &["key"]), None);
        assert_eq!(scrub_worktree_keys_from_json(Some(""), &["key"]), None);
        assert_eq!(scrub_worktree_keys_from_json(Some("   "), &["key"]), None);
    }

    #[test]
    fn returns_none_for_malformed_json() {
        assert_eq!(
            scrub_worktree_keys_from_json(Some(r#"{"key": "broken""#), &["key"]),
            None
        );
    }

    #[test]
    fn returns_none_for_non_object_json() {
        assert_eq!(
            scrub_worktree_keys_from_json(Some(r#"["key"]"#), &["key"]),
            None
        );
        assert_eq!(
            scrub_worktree_keys_from_json(Some(r#""string""#), &["key"]),
            None
        );
        assert_eq!(
            scrub_worktree_keys_from_json(Some(r#"true"#), &["key"]),
            None
        );
        assert_eq!(
            scrub_worktree_keys_from_json(Some(r#"123"#), &["key"]),
            None
        );
        assert_eq!(
            scrub_worktree_keys_from_json(Some(r#"null"#), &["key"]),
            None
        );
    }

    #[test]
    fn returns_none_when_no_keys_match() {
        let raw = r#"{"other_key": "value"}"#;
        assert_eq!(scrub_worktree_keys_from_json(Some(raw), &["key"]), None);
    }

    #[test]
    fn removes_matching_keys_and_returns_serialized_json() {
        let raw = r#"{"keep": 1, "remove1": 2, "remove2": 3}"#;
        let result = scrub_worktree_keys_from_json(Some(raw), &["remove1", "remove2", "missing"]);

        let parsed: serde_json::Value =
            serde_json::from_str(&result.expect("should return modified json")).unwrap();
        assert_eq!(parsed, json!({"keep": 1}));
    }

    #[test]
    fn removes_matching_keys_when_multiple_present_and_returns_empty_object_if_empty() {
        let raw = r#"{"remove_me": "yes"}"#;
        let result = scrub_worktree_keys_from_json(Some(raw), &["remove_me"]);

        let parsed: serde_json::Value = serde_json::from_str(&result.unwrap()).unwrap();
        assert_eq!(parsed, json!({}));
    }

    #[tokio::test]
    async fn review_entry_preserves_guards_and_creates_one_review_with_work_context_pg() {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        sqlx::raw_sql(
            r#"INSERT INTO agents(id, name, discord_channel_cc, discord_channel_cdx)
               VALUES ('a','A','111','222'), ('solo','Solo','333',NULL);
               INSERT INTO kv_meta(key,value) VALUES ('review_enabled','false')
               ON CONFLICT(key) DO UPDATE SET value='false';
               INSERT INTO kanban_cards(id,title,status,assigned_agent_id,review_round,metadata)
               VALUES ('off','c','review','a',0,NULL), ('single','c','review','solo',0,NULL),
                      ('cap','c','review','a',3,'{"advance_review_round_on_next_review":true}'),
                      ('busy','c','review','a',0,NULL), ('ok','c','review','a',0,NULL)"#,
        )
        .execute(&pool)
        .await
        .unwrap();
        let off = enter_review_pg(&pool, "off", None).await.unwrap();
        assert_eq!(json!(off)["kind"], "complete");

        sqlx::raw_sql(
            r#"UPDATE kv_meta SET value='true' WHERE key='review_enabled';
               INSERT INTO task_dispatches(id, kanban_card_id, dispatch_type, status, result, context)
               VALUES ('active','busy','rework','pending',NULL,NULL),
                      ('parent','ok','implementation','completed',
                       '{"work_outcome":"noop","completed_commit":"abc"}',
                       '{"slot_index":"2","entry_id":"entry-slot"}')"#,
        )
        .execute(&pool)
        .await
        .unwrap();
        let single = enter_review_pg(&pool, "single", None).await.unwrap();
        assert_eq!(json!(single)["kind"], "complete");
        let cap = enter_review_pg(&pool, "cap", None).await.unwrap();
        let escalation = json!(cap);
        assert_eq!(escalation["kind"], "escalate");
        assert_eq!(escalation["review_round"], 3);
        let busy = enter_review_pg(&pool, "busy", None).await.unwrap();
        assert_eq!(json!(busy)["kind"], "skipped");
        let first = enter_review_pg(&pool, "ok", None).await.unwrap();
        assert_eq!(json!(first)["kind"], "dispatched");
        let repeat = enter_review_pg(&pool, "ok", None).await.unwrap();
        assert_eq!(json!(repeat)["kind"], "skipped");

        let rows: Vec<(String, i64, i64, Value)> = sqlx::query_as(
            "SELECT kanban_card_id,
                    (SELECT review_round FROM kanban_cards WHERE id='cap' AND metadata ? 'advance_review_round_on_next_review'),
                    (SELECT review_round FROM card_review_state WHERE card_id='busy' AND state='reviewing'),
                    context::jsonb
             FROM task_dispatches WHERE dispatch_type='review'
               AND (SELECT review_round FROM kanban_cards WHERE id='off')=0",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), 1);
        let (card, cap_round, busy_round, context) = &rows[0];
        assert_eq!((card.as_str(), *cap_round, *busy_round), ("ok", 3, 1));
        assert_eq!(context["parent_dispatch_id"], "parent");
        assert_eq!(context["entry_id"], "entry-slot");
        assert_eq!(context["slot_index"], 2);
        assert_eq!(context["review_mode"], "noop_verification");
        let (ctx, _) = review_work_context(
            "parent",
            &json!({"completed_commit":"abc","completed_worktree_path":"/repo","completed_branch":"wt/slot"}),
            &Value::Null,
        );
        assert_eq!(ctx["reviewed_commit"], "abc");
        assert_eq!(ctx["worktree_path"], "/repo");
        assert_eq!(ctx["branch"], "wt/slot");
        pool.close().await;
        db.drop().await;
    }
}

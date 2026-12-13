use rquickjs::{Ctx, Function, Object, Result as JsResult};
use serde_json::json;
use sqlx::{PgPool, Row as SqlxRow};

pub(crate) const ADVANCE_REVIEW_ROUND_HINT_KEY: &str = "advance_review_round_on_next_review";

pub(super) fn register_review_ops<'js>(ctx: &Ctx<'js>, pg_pool: Option<PgPool>) -> JsResult<()> {
    let ad: Object<'js> = ctx.globals().get("agentdesk")?;
    let review_obj = Object::new(ctx.clone())?;

    let pg_verdict = pg_pool.clone();
    review_obj.set(
        "__getVerdictRaw",
        Function::new(ctx.clone(), move |card_id: String| -> String {
            match pg_verdict.as_ref() {
                Some(pool) => review_get_verdict_raw_pg(pool, &card_id),
                None => json!({
                    "error": "postgres backend is required for review.getVerdict"
                })
                .to_string(),
            }
        })?,
    )?;

    let pg_enter = pg_pool.clone();
    review_obj.set(
        "__enterRaw",
        Function::new(ctx.clone(), move |card_id: String| -> String {
            let Some(pool) = pg_enter.as_ref() else {
                return json!({"error":"postgres backend is required for review.enter"})
                    .to_string();
            };
            review_query_pg(pool, &card_id, "enter", |pool, card_id| async move {
                Ok(json!(
                    crate::kanban::enter_review_pg(&pool, &card_id, None).await?
                ))
            })
        })?,
    )?;

    let pg_entry = pg_pool.clone();
    review_obj.set(
        "__entryContextRaw",
        Function::new(ctx.clone(), move |card_id: String| -> String {
            match pg_entry.as_ref() {
                Some(pool) => review_entry_context_raw_pg(pool, &card_id),
                None => json!({
                    "error": "postgres backend is required for review.entryContext"
                })
                .to_string(),
            }
        })?,
    )?;

    let pg_record = pg_pool.clone();
    review_obj.set(
        "__recordEntryRaw",
        Function::new(
            ctx.clone(),
            move |card_id: String, opts_json: String| -> String {
                match pg_record.as_ref() {
                    Some(pool) => review_record_entry_raw_pg(pool, &card_id, &opts_json),
                    None => json!({
                        "error": "postgres backend is required for review.recordEntry"
                    })
                    .to_string(),
                }
            },
        )?,
    )?;

    let pg_active_work = pg_pool;
    review_obj.set(
        "__hasActiveWorkRaw",
        Function::new(ctx.clone(), move |card_id: String| -> String {
            match pg_active_work.as_ref() {
                Some(pool) => review_has_active_work_raw_pg(pool, &card_id),
                None => json!({
                    "error": "postgres backend is required for review.hasActiveWork"
                })
                .to_string(),
            }
        })?,
    )?;

    ad.set("review", review_obj)?;

    ctx.eval::<(), _>(
        r#"
        (function() {
            agentdesk.review.getVerdict = function(cardId) {
                var result = JSON.parse(agentdesk.review.__getVerdictRaw(cardId || ""));
                if (result.error) throw new Error(result.error);
                return result.review || null;
            };
            agentdesk.review.enter = function(cardId) {
                var result = JSON.parse(agentdesk.review.__enterRaw(cardId || ""));
                if (result.error) throw new Error(result.error);
                return result;
            };
            agentdesk.review.entryContext = function(cardId) {
                var result = JSON.parse(agentdesk.review.__entryContextRaw(cardId || ""));
                if (result.error) throw new Error(result.error);
                return result.entry || null;
            };
            agentdesk.review.recordEntry = function(cardId, opts) {
                var result = JSON.parse(
                    agentdesk.review.__recordEntryRaw(cardId || "", JSON.stringify(opts || {}))
                );
                if (result.error) throw new Error(result.error);
                return result;
            };
            agentdesk.review.hasActiveWork = function(cardId) {
                var result = JSON.parse(agentdesk.review.__hasActiveWorkRaw(cardId || ""));
                if (result.error) throw new Error(result.error);
                return !!result.has_active_work;
            };
        })();
        "#,
    )?;

    Ok(())
}

/// Ensure a Rust-side error string is valid JSON so the JS wrapper's
/// `JSON.parse` does not fail with "unexpected token". Future errors from
/// `block_on_pg_result` come through as raw `String` (not JSON), whereas
/// runtime errors are already JSON-wrapped by the map_runtime_error closure —
/// this normalizer covers both paths.
pub(crate) fn ensure_js_error_json(raw: String) -> String {
    if raw.trim_start().starts_with('{') {
        raw
    } else {
        json!({ "error": raw }).to_string()
    }
}

fn review_get_verdict_raw_pg(pool: &PgPool, card_id: &str) -> String {
    let card_id = card_id.to_string();
    let result = crate::utils::async_bridge::block_on_pg_result(
        pool,
        move |bridge_pool| async move {
            let review = sqlx::query(
                "SELECT kc.id,
                        rs.review_round,
                        rs.state,
                        rs.pending_dispatch_id,
                        rs.last_verdict,
                        rs.last_decision,
                        rs.decided_by,
                        rs.decided_at::text AS decided_at,
                        rs.review_entered_at::text AS review_entered_at,
                        rs.updated_at::text AS updated_at,
                        (
                            SELECT td.result ->> 'verdict'
                            FROM task_dispatches td
                            WHERE td.kanban_card_id = kc.id
                              AND td.dispatch_type = 'review'
                              AND td.status = 'completed'
                            ORDER BY COALESCE(td.completed_at, td.updated_at) DESC
                            LIMIT 1
                        ) AS latest_dispatch_verdict
                 FROM kanban_cards kc
                 LEFT JOIN card_review_state rs ON rs.card_id = kc.id
                 WHERE kc.id = $1",
            )
            .bind(&card_id)
            .fetch_optional(&bridge_pool)
            .await
            .map_err(|error| format!("load postgres review verdict for {card_id}: {error}"))?
            .map(|row| -> Result<serde_json::Value, String> {
                let state = row
                    .try_get::<Option<String>, _>("state")
                    .map_err(|error| format!("decode review state for {card_id}: {error}"))?
                    .unwrap_or_else(|| "idle".to_string());
                let last_verdict = row
                    .try_get::<Option<String>, _>("last_verdict")
                    .map_err(|error| format!("decode last_verdict for {card_id}: {error}"))?;
                let latest_dispatch_verdict = row
                    .try_get::<Option<String>, _>("latest_dispatch_verdict")
                    .map_err(|error| {
                        format!("decode latest dispatch verdict for {card_id}: {error}")
                    })?;
                let verdict = last_verdict.clone().or(latest_dispatch_verdict.clone());
                let source = if last_verdict.is_some() {
                    "review_state"
                } else if latest_dispatch_verdict.is_some() {
                    "dispatch_result"
                } else {
                    "none"
                };
                Ok(json!({
                    "card_id": row.try_get::<String, _>("id").map_err(|error| format!("decode card id for {card_id}: {error}"))?,
                    "review_round": row.try_get::<Option<i64>, _>("review_round").map_err(|error| format!("decode review_round for {card_id}: {error}"))?.unwrap_or(0),
                    "state": state,
                    "verdict": verdict,
                    "pending_dispatch_id": row.try_get::<Option<String>, _>("pending_dispatch_id").map_err(|error| format!("decode pending_dispatch_id for {card_id}: {error}"))?,
                    "decision": row.try_get::<Option<String>, _>("last_decision").map_err(|error| format!("decode last_decision for {card_id}: {error}"))?,
                    "decided_by": row.try_get::<Option<String>, _>("decided_by").map_err(|error| format!("decode decided_by for {card_id}: {error}"))?,
                    "decided_at": row.try_get::<Option<String>, _>("decided_at").map_err(|error| format!("decode decided_at for {card_id}: {error}"))?,
                    "review_entered_at": row.try_get::<Option<String>, _>("review_entered_at").map_err(|error| format!("decode review_entered_at for {card_id}: {error}"))?,
                    "updated_at": row.try_get::<Option<String>, _>("updated_at").map_err(|error| format!("decode updated_at for {card_id}: {error}"))?,
                    "source": source,
                }))
            })
            .transpose()?;

            Ok(json!({ "review": review }).to_string())
        },
        |error| json!({ "error": error }).to_string(),
    );

    match result {
        Ok(value) => value,
        Err(raw) => ensure_js_error_json(raw),
    }
}

fn review_entry_context_raw_pg(pool: &PgPool, card_id: &str) -> String {
    review_query_pg(pool, card_id, "entryContext", |pool, card_id| async move {
        let mut conn = pool.acquire().await?;
        let entry = crate::kanban::review_entry_context_pg(&mut conn, &card_id).await?;
        Ok(json!({"entry": entry}))
    })
}

fn review_record_entry_raw_pg(pool: &PgPool, card_id: &str, opts_json: &str) -> String {
    let opts: serde_json::Value = if opts_json.trim().is_empty() {
        json!({})
    } else {
        match serde_json::from_str(opts_json) {
            Ok(opts) => opts,
            Err(error) => {
                return json!({"error": format!("invalid review.recordEntry opts: {error}")})
                    .to_string();
            }
        }
    };
    review_query_pg(
        pool,
        card_id,
        "recordEntry",
        move |pool, card_id| async move {
            let mut conn = pool.acquire().await?;
            let changed = crate::kanban::record_review_round_pg(
                &mut conn,
                &card_id,
                opts["review_round"].as_i64(),
                opts["exclude_status"]
                    .as_str()
                    .filter(|v| !v.trim().is_empty()),
            )
            .await?;
            Ok(json!({"ok": true, "rows_affected": changed, "changed": changed > 0}))
        },
    )
}

fn review_has_active_work_raw_pg(pool: &PgPool, card_id: &str) -> String {
    review_query_pg(pool, card_id, "hasActiveWork", |pool, card_id| async move {
        let active = crate::kanban::review_has_active_work_pg(&pool, &card_id).await?;
        Ok(json!({"has_active_work": active}))
    })
}

fn review_query_pg<F, Fut>(pool: &PgPool, card_id: &str, op: &str, query: F) -> String
where
    F: FnOnce(PgPool, String) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = anyhow::Result<serde_json::Value>> + Send + 'static,
{
    if card_id.trim().is_empty() {
        return json!({"error": format!("review.{op} requires card_id")}).to_string();
    }
    let id = card_id.to_owned();
    match crate::utils::async_bridge::block_on_pg_result(
        pool,
        move |pool| query(pool, id),
        |error| anyhow::anyhow!(error),
    ) {
        Ok(value) => value.to_string(),
        Err(error) => json!({"error":error.to_string()}).to_string(),
    }
}

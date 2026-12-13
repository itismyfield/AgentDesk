use super::{RuntimeSupervisor, SupervisorSignal};
use crate::pipeline::{self, TransitionType};
use serde_json::{Value, json};
use sqlx::PgPool;

impl RuntimeSupervisor {
    pub(crate) fn server_boot_at(&self) -> Result<Option<String>, String> {
        self.kv_get("server_boot_at")
    }
}

pub(crate) fn orphan_candidates_pg(
    pool: &PgPool,
    in_progress: Option<String>,
) -> Result<Vec<Value>, String> {
    crate::utils::async_bridge::block_on_pg_result(
        pool,
        move |pool| async move {
            let rows = sqlx::query_as::<_, (String, String, String)>(
                "SELECT td.id, td.kanban_card_id, td.dispatch_type
             FROM task_dispatches td
             JOIN kanban_cards kc ON kc.id = td.kanban_card_id
             WHERE kc.status = $1
             AND td.status = 'pending'
             AND kc.latest_dispatch_id = td.id
             AND td.dispatch_type IN ('implementation', 'rework')
             AND td.created_at < datetime('now', '-5 minutes')
             AND NOT EXISTS (
               SELECT 1 FROM sessions s
               WHERE s.active_dispatch_id = td.id AND s.status IN ('turn_active', 'working')
             )",
            )
            .bind(in_progress)
            .fetch_all(&pool)
            .await
            .map_err(|error| error.to_string())?;
            Ok(rows
                .into_iter()
                .map(|(dispatch_id, card_id, dispatch_type)| {
                    json!({
                        "dispatch_id": dispatch_id,
                        "card_id": card_id,
                        "dispatch_type": dispatch_type,
                        "detected_from": "timeouts._section_K",
                    })
                })
                .collect())
        },
        |error| error,
    )
}

pub fn maintain_orphan_dispatches_pg(pool: &PgPool) -> Result<(), String> {
    let supervisor = RuntimeSupervisor::new(Some(pool.clone()));
    if let Some(boot) = supervisor.server_boot_at()?
        && let Ok(at) = chrono::DateTime::parse_from_rfc3339(&format!("{boot}Z"))
        && chrono::Utc::now().timestamp_millis() - at.timestamp_millis() < 600_000
    {
        return Ok(());
    }
    pipeline::ensure_loaded();
    let Some(config) = pipeline::try_get() else {
        return Ok(());
    };
    let initial = config
        .dispatchable_states()
        .into_iter()
        .find(|id| {
            config
                .transitions
                .iter()
                .all(|t| t.to != *id || t.transition_type == TransitionType::Free)
        })
        .unwrap_or("requested");
    let in_progress = config
        .transitions
        .iter()
        .find(|t| t.from == initial && t.transition_type == TransitionType::Gated)
        .map(|t| t.to.clone());
    for evidence in orphan_candidates_pg(pool, in_progress)? {
        let dispatch = evidence["dispatch_id"].as_str().unwrap_or_default();
        let card = evidence["card_id"].as_str().unwrap_or_default();
        match supervisor.emit_signal(SupervisorSignal::OrphanCandidate, evidence.clone()) {
            Ok(decision) if decision.executed => tracing::warn!(target: "policy",
                "[orphan-recovery] Supervisor resumed orphaned dispatch {dispatch} → card {card} → {initial}"),
            Ok(decision) => tracing::info!(target: "policy", note = ?decision.note,
                "[orphan-recovery] Supervisor skipped {dispatch}"),
            Err(error) => tracing::error!(target: "policy",
                "[orphan-recovery] Supervisor emit failed for {dispatch}: {error}"),
        }
    }
    Ok(())
}

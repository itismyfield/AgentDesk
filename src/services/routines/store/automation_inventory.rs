use anyhow::{Result, anyhow};
use chrono::{DateTime, Utc};

use super::{RoutineStore, bounded_observation_push};

impl RoutineStore {
    pub async fn fetch_active_routine_automation_inventory(
        &self,
        max_items: usize,
        max_payload_bytes: usize,
    ) -> Result<Vec<serde_json::Value>> {
        let limit = (max_items as i64).min(100);
        let rows: Vec<(String, String, DateTime<Utc>)> = sqlx::query_as(
            r#"
            SELECT script_ref, name, updated_at
            FROM routines
            WHERE status <> 'detached' AND script_ref IS NOT NULL
            ORDER BY updated_at DESC
            LIMIT $1
            "#,
        )
        .bind(limit)
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| anyhow!("fetch active routine automation inventory: {e}"))?;

        let (mut inventory, mut total_bytes) = (Vec::with_capacity(rows.len()), 0);
        for (script_ref, name, updated_at) in rows {
            let item = serde_json::json!({
                "pattern_id": format!("{script_ref}:*"),
                "status": "implemented",
                "reason": "registered routine",
                "source_ref": format!("routine:{name}"),
                "updated_at": updated_at.to_rfc3339(),
            });
            if !bounded_observation_push(
                &mut inventory,
                &mut total_bytes,
                max_items,
                max_payload_bytes,
                item,
            ) {
                break;
            }
        }
        Ok(inventory)
    }
}

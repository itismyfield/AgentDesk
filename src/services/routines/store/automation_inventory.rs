use anyhow::{Result, anyhow};
use chrono::{DateTime, Utc};
use sqlx::Row;

use super::RoutineStore;

impl RoutineStore {
    pub async fn fetch_active_routine_automation_inventory(
        &self,
        max_items: usize,
        max_payload_bytes: usize,
    ) -> Result<Vec<serde_json::Value>> {
        let limit = (max_items as i64).min(100);
        let rows = sqlx::query(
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

        let mut inventory = Vec::with_capacity(rows.len());
        let mut total_bytes: usize = 0;

        for row in &rows {
            let script_ref: String = row.try_get("script_ref").unwrap_or_default();
            let name: String = row.try_get("name").unwrap_or_default();
            let updated_at: DateTime<Utc> =
                row.try_get("updated_at").unwrap_or_else(|_| Utc::now());

            let item = serde_json::json!({
                "pattern_id": format!("{script_ref}:*"),
                "status": "implemented",
                "reason": "registered routine",
                "source_ref": format!("routine:{name}"),
                "updated_at": updated_at.to_rfc3339(),
            });

            let bytes = item.to_string().len();
            if total_bytes + bytes > max_payload_bytes {
                break;
            }
            total_bytes += bytes;
            inventory.push(item);
        }

        Ok(inventory)
    }
}

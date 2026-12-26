use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{PgPool, Row};

use crate::db::session_status::{
    AWAITING_BG, TURN_ACTIVE, is_terminal_status, normalize_session_status, presence_status,
};

pub const STALE_CHILD_WINDOW_SECS: i64 = 24 * 60 * 60;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChildInventoryItem {
    pub id: i64,
    pub session_key: String,
    pub purpose: Option<String>,
    pub spawned_at: Option<DateTime<Utc>>,
    pub closed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ChildInventorySummary {
    pub alive: Vec<ChildInventoryItem>,
    pub stale_alive: Vec<ChildInventoryItem>,
    pub closed_count: usize,
}

impl ChildInventorySummary {
    pub fn effective_active_children(&self, recorded_active_children: i32) -> i32 {
        if self.alive.is_empty() && self.stale_alive.is_empty() && self.closed_count == 0 {
            return recorded_active_children.max(0);
        }
        i32::try_from(self.alive.len()).unwrap_or(i32::MAX)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum VisualStatus {
    Active,
    IdleBgWait,
    IdleNoPending,
}

impl VisualStatus {
    pub fn code(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::IdleBgWait => "idle-bg-wait",
            Self::IdleNoPending => "idle-no-pending",
        }
    }

    pub fn emoji(self) -> &'static str {
        match self {
            Self::Active => "🟢",
            Self::IdleBgWait => "💤",
            Self::IdleNoPending => "⚪",
        }
    }

    pub fn display(self) -> String {
        format!("{} {}", self.emoji(), self.code())
    }
}

pub fn derive_visual_status(
    raw: Option<&str>,
    busy: Option<bool>,
    active_children: i32,
) -> VisualStatus {
    match presence_status(raw, busy)
        .unwrap_or_else(|| normalize_session_status(raw, active_children))
    {
        TURN_ACTIVE => VisualStatus::Active,
        AWAITING_BG => VisualStatus::IdleBgWait,
        status if active_children > 0 && !is_terminal_status(status) => VisualStatus::IdleBgWait,
        _ => VisualStatus::IdleNoPending,
    }
}

pub async fn load_child_inventory_by_parent_key_pg(
    pool: &PgPool,
    parent_session_key: &str,
) -> Result<ChildInventorySummary, sqlx::Error> {
    let parent_session_key = parent_session_key.trim();
    if parent_session_key.is_empty() {
        return Ok(ChildInventorySummary::default());
    }

    let rows = sqlx::query(
        "SELECT c.id,
                COALESCE(c.session_key, '') AS session_key,
                c.purpose,
                c.spawned_at,
                c.closed_at
           FROM sessions p
           JOIN sessions c ON c.parent_session_id = p.id
          WHERE p.session_key = $1
          ORDER BY c.spawned_at ASC NULLS LAST, c.id ASC",
    )
    .bind(parent_session_key)
    .fetch_all(pool)
    .await?;

    let mut summary = ChildInventorySummary::default();
    for row in rows {
        let item = ChildInventoryItem {
            id: row.try_get("id")?,
            session_key: row.try_get("session_key")?,
            purpose: row.try_get("purpose").ok().flatten(),
            spawned_at: row.try_get("spawned_at").ok().flatten(),
            closed_at: row.try_get("closed_at").ok().flatten(),
        };
        if item.closed_at.is_some() {
            summary.closed_count += 1;
        } else if child_item_is_stale_alive(&item, Utc::now()) {
            summary.stale_alive.push(item);
        } else {
            summary.alive.push(item);
        }
    }

    Ok(summary)
}

fn child_item_is_stale_alive(item: &ChildInventoryItem, now: DateTime<Utc>) -> bool {
    item.closed_at.is_none()
        && item
            .spawned_at
            .map(|spawned| {
                now.signed_duration_since(spawned).num_seconds() >= STALE_CHILD_WINDOW_SECS
            })
            .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_live_sessions_wait_for_children() {
        use super::{VisualStatus, derive_visual_status};
        for (status, expected) in [
            ("disconnected", VisualStatus::IdleNoPending),
            ("aborted", VisualStatus::IdleNoPending),
            ("idle", VisualStatus::IdleBgWait),
            ("awaiting_user", VisualStatus::IdleBgWait),
        ] {
            assert_eq!(derive_visual_status(Some(status), None, 3), expected);
        }
    }
}

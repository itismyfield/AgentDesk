use chrono::{DateTime, NaiveDateTime, Utc};

use crate::db::session_status::{
    AWAITING_BG, IDLE, TURN_ACTIVE, is_active_status, normalize_session_status, presence_status,
};

const REMOTE_HEARTBEAT_GRACE_SECS: i64 = 90;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveSessionState {
    pub status: &'static str,
    pub is_working: bool,
}

impl EffectiveSessionState {
    pub fn apply_presence(&mut self, raw: Option<&str>, busy: Option<bool>) {
        if self.status == IDLE && raw.is_some_and(is_active_status) {
            return;
        }
        self.apply_current_presence(busy);
    }

    pub(crate) fn apply_current_presence(&mut self, busy: Option<bool>) {
        if let Some(status) = presence_status(Some(self.status), busy) {
            self.status = status;
            self.is_working = status != IDLE;
        }
    }
}

#[derive(Default)]
pub struct SessionActivityResolver;

impl SessionActivityResolver {
    pub fn new() -> Self {
        Self
    }

    pub fn resolve(
        &mut self,
        raw_status: Option<&str>,
        last_heartbeat: Option<&str>,
    ) -> EffectiveSessionState {
        let now = Utc::now();
        let status = match normalize_session_status(raw_status, 0) {
            TURN_ACTIVE if !heartbeat_is_recent(last_heartbeat, now) => IDLE,
            status => status,
        };
        EffectiveSessionState {
            status,
            is_working: matches!(status, TURN_ACTIVE | AWAITING_BG),
        }
    }
}

fn heartbeat_is_recent(last_heartbeat: Option<&str>, now: DateTime<Utc>) -> bool {
    let Some(raw) = last_heartbeat
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return false;
    };
    let parsed = DateTime::parse_from_rfc3339(raw)
        .map(|value| value.with_timezone(&Utc))
        .ok()
        .or_else(|| {
            NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S")
                .ok()
                .map(|value| DateTime::<Utc>::from_naive_utc_and_offset(value, Utc))
        });

    parsed
        .map(|value| (now - value).num_seconds() <= REMOTE_HEARTBEAT_GRACE_SECS)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(secs_ago: i64) -> String {
        (Utc::now() - chrono::Duration::seconds(secs_ago))
            .format("%Y-%m-%d %H:%M:%S")
            .to_string()
    }

    #[test]
    fn resolve_db_only_uses_heartbeat_not_tmux_for_local_keys() {
        let mut resolver = SessionActivityResolver::new();

        let recent = resolver.resolve(Some("turn_active"), Some(&ts(5)));
        assert!(
            recent.is_working,
            "recent heartbeat ⇒ working via heartbeat path, no tmux probe"
        );

        let stale = resolver.resolve(Some("turn_active"), Some(&ts(900)));
        assert!(
            !stale.is_working,
            "stale heartbeat ⇒ not working (db-only verdict)"
        );
    }

    #[test]
    fn resolve_db_only_unknown_heartbeat_is_not_working() {
        let mut resolver = SessionActivityResolver::new();
        let state = resolver.resolve(Some("turn_active"), None);
        assert!(!state.is_working);
    }
}

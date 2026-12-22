use std::collections::HashSet;
use std::process::Command;

use chrono::{DateTime, NaiveDateTime, Utc};

use crate::db::session_status::{
    AWAITING_BG, AWAITING_USER, DISCONNECTED, IDLE, is_active_status, is_bg_wait_status,
    is_terminal_status, is_user_wait_status, normalize_session_status,
};
use crate::domain::session_identity::SessionIdentity;

const REMOTE_HEARTBEAT_GRACE_SECS: i64 = 90;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveSessionState {
    pub status: &'static str,
    pub active_dispatch_id: Option<String>,
    pub is_working: bool,
}

#[derive(Default)]
pub struct SessionActivityResolver {
    pub local_host_aliases: Option<HashSet<String>>,
}

impl SessionActivityResolver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn needs_local_probe(
        &mut self,
        session_key: &str,
        raw_status: Option<&str>,
        active_dispatch_id: Option<&str>,
    ) -> bool {
        let status = normalize_session_status(raw_status, 0);
        !is_terminal_status(status)
            && has_work_signal(status, active_dispatch_id)
            && parse_session_key(session_key)
                .is_some_and(|(host, _)| self.local_host_aliases().contains(&host))
    }

    pub fn resolve(
        &mut self,
        session_key: Option<&str>,
        raw_status: Option<&str>,
        active_dispatch_id: Option<&str>,
        last_heartbeat: Option<&str>,
    ) -> EffectiveSessionState {
        self.resolve_db_only(session_key, raw_status, active_dispatch_id, last_heartbeat)
    }

    pub fn resolve_db_only(
        &mut self,
        _session_key: Option<&str>,
        raw_status: Option<&str>,
        active_dispatch_id: Option<&str>,
        last_heartbeat: Option<&str>,
    ) -> EffectiveSessionState {
        let now = Utc::now();
        let status = normalize_session_status(raw_status, 0);
        if is_terminal_status(status) {
            return EffectiveSessionState {
                status,
                active_dispatch_id: None,
                is_working: false,
            };
        }

        let has_work_signal = has_work_signal(status, active_dispatch_id);
        let is_live = has_work_signal && heartbeat_is_recent(last_heartbeat, now);
        let effective_status = if is_live && has_work_signal {
            crate::db::session_status::TURN_ACTIVE
        } else if is_bg_wait_status(status) {
            AWAITING_BG
        } else if is_user_wait_status(status) {
            if status == IDLE { IDLE } else { AWAITING_USER }
        } else if status == DISCONNECTED {
            DISCONNECTED
        } else {
            IDLE
        };

        EffectiveSessionState {
            status: effective_status,
            active_dispatch_id: if is_live {
                active_dispatch_id.map(str::to_string)
            } else {
                None
            },
            is_working: effective_status == crate::db::session_status::TURN_ACTIVE
                || effective_status == AWAITING_BG,
        }
    }

    fn local_host_aliases(&mut self) -> &HashSet<String> {
        if self.local_host_aliases.is_none() {
            self.local_host_aliases = Some(load_local_host_aliases());
        }
        self.local_host_aliases
            .as_ref()
            .expect("local_host_aliases initialized")
    }
}

fn load_local_host_aliases() -> HashSet<String> {
    let mut aliases = HashSet::new();
    for args in [vec!["-s"], Vec::<&str>::new()] {
        let mut cmd = Command::new("hostname");
        cmd.args(&args);
        if let Ok(output) = cmd.output() {
            if output.status.success() {
                if let Ok(text) = String::from_utf8(output.stdout) {
                    if let Some(host) = normalize_host(&text) {
                        aliases.insert(host);
                    }
                }
            }
        }
    }
    aliases
}

fn has_work_signal(status: &str, active_dispatch_id: Option<&str>) -> bool {
    is_active_status(status) || active_dispatch_id.is_some()
}

fn parse_session_key(session_key: &str) -> Option<(String, String)> {
    let identity = SessionIdentity::parse(session_key)?;
    let host = normalize_host(&identity.host)?;
    Some((host, identity.tmux_name))
}

fn normalize_host(host: &str) -> Option<String> {
    let trimmed = host.trim().trim_end_matches(".local").trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_ascii_lowercase())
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
        resolver.local_host_aliases = Some(HashSet::from(["localbox".to_string()]));

        let recent = resolver.resolve_db_only(
            Some("localbox:codex-chan-1"),
            Some("turn_active"),
            Some("dispatch-1"),
            Some(&ts(5)),
        );
        assert!(
            recent.is_working,
            "recent heartbeat ⇒ working via heartbeat path, no tmux probe"
        );

        let stale = resolver.resolve_db_only(
            Some("localbox:codex-chan-1"),
            Some("turn_active"),
            Some("dispatch-1"),
            Some(&ts(900)),
        );
        assert!(
            !stale.is_working,
            "stale heartbeat ⇒ not working (db-only verdict)"
        );

        assert_eq!(stale.active_dispatch_id, None);
    }

    /// An unknown heartbeat in db-only mode reads as not-live (cannot prove fresh).
    #[test]
    fn resolve_db_only_unknown_heartbeat_is_not_working() {
        let mut resolver = SessionActivityResolver::new();
        let state = resolver.resolve_db_only(
            Some("localbox:codex-chan-2"),
            Some("turn_active"),
            Some("dispatch-2"),
            None,
        );
        assert!(!state.is_working);
    }

    #[test]
    fn parse_session_key_accepts_namespaced_keys() {
        assert_eq!(
            parse_session_key("codex/hash123/LocalBox.local:AgentDesk-codex-adk-cdx"),
            Some((
                "localbox".to_string(),
                "AgentDesk-codex-adk-cdx".to_string()
            ))
        );
    }

    #[test]
    fn parse_session_key_preserves_legacy_host_alias_keys() {
        assert_eq!(
            parse_session_key("remote-host/LocalBox.local:codex-1234"),
            Some(("localbox".to_string(), "codex-1234".to_string()))
        );
    }
}

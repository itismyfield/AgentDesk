//! These are **pure** `Value -> Value` transformers. The caller
//! (`super::client`) owns HTTP fetching and stdout emission, which keeps this
//! module free of side effects and trivially unit-testable. Shapes use
//! `snake_case` keys, carry no ANSI escapes, and never embed human prose inside
//! values — a script can consume them without re-parsing sentences.

use serde_json::{Value, json};

/// `agentdesk status --json`
pub(crate) fn status(base_url: &str, health: &Value, sessions: &Value) -> Value {
    let version = health
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let server_status = health
        .get("status")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| {
            let ok = health.get("ok").and_then(Value::as_bool).unwrap_or(false);
            let db = health.get("db").and_then(Value::as_bool).unwrap_or(false);
            if ok && db { "healthy" } else { "degraded" }.to_string()
        });

    let sessions_list = sessions
        .get("sessions")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let (total_sessions, working_sessions) = session_tallies(sessions_list);

    json!({
        "base_url": base_url,
        "server": {
            "status": server_status,
            "version": version,
        },
        "discord": discord_summary(health),
        "sessions": {
            "total": total_sessions,
            "working": working_sessions,
        },
    })
}

/// Structured Discord provider health for the `status` JSON payload. Mirrors
/// the data behind the text one-liner but keeps the connected/offline provider
/// names as arrays instead of a prose string.
fn discord_summary(health: &Value) -> Value {
    let Some(providers) = health.get("providers").and_then(Value::as_array) else {
        return json!({
            "available": false,
            "total": 0,
            "connected": [],
            "offline": [],
        });
    };
    let connected: Vec<String> = providers
        .iter()
        .filter(|p| p.get("connected").and_then(Value::as_bool) == Some(true))
        .filter_map(|p| p.get("name").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    let offline: Vec<String> = providers
        .iter()
        .filter(|p| p.get("connected").and_then(Value::as_bool) != Some(true))
        .filter_map(|p| p.get("name").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    json!({
        "available": true,
        "total": providers.len(),
        "connected": connected,
        "offline": offline,
    })
}

pub(super) fn session_tallies(sessions: &[Value]) -> (usize, usize) {
    let mut working = 0;
    for session in sessions {
        if matches!(
            session["status"].as_str(),
            Some("turn_active" | "awaiting_bg" | "working")
        ) {
            working += 1;
        }
    }
    (sessions.len(), working)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn status_projects_counts_and_discord() {
        let health = json!({
            "status": "healthy",
            "version": "9.9.9",
            "providers": [
                {"name": "announce", "connected": true},
                {"name": "cc", "connected": false},
            ],
        });
        let sessions = json!({
            "sessions": [
                {"status": "turn_active", "active_dispatch_id": "d1"},
                {"status": "awaiting_bg", "active_dispatch_id": ""},
                {"status": "working"},
                {"status": "idle", "active_dispatch_id": null},
                {"active_dispatch_id": 0},
                {"status": 7, "active_dispatch_id": false},
            ]
        });
        let out = status("http://127.0.0.1:8080", &health, &sessions);
        assert_eq!(out["base_url"], "http://127.0.0.1:8080");
        assert_eq!(out["server"]["status"], "healthy");
        assert_eq!(out["server"]["version"], "9.9.9");
        assert_eq!(out["discord"]["available"], true);
        assert_eq!(out["discord"]["total"], 2);
        assert_eq!(out["discord"]["connected"], json!(["announce"]));
        assert_eq!(out["discord"]["offline"], json!(["cc"]));
        let (total, working) = session_tallies(sessions["sessions"].as_array().unwrap());
        assert_eq!((total, working), (6, 3));
        assert_eq!(out["sessions"]["total"], total);
        assert_eq!(out["sessions"]["working"], working);
    }

    #[test]
    fn status_is_tolerant_of_missing_sections() {
        let out = status("u", &json!({}), &json!({}));
        // Degraded fallback + zeroed tallies, still a valid object.
        assert_eq!(out["server"]["status"], "degraded");
        assert_eq!(out["server"]["version"], "unknown");
        assert_eq!(out["discord"]["available"], false);
        assert_eq!(out["sessions"]["total"], 0);
    }
}

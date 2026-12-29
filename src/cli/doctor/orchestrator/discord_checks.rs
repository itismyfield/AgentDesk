use serde_json::Value;

use super::{
    Check, CheckGroup, CheckTemplate, HealthSnapshot, SecurityExposure, dcserver_log_hint, health,
    health_detail_endpoint, health_endpoint, highest_reason_severity,
};

pub(super) fn discord_bot_check_from_health(base: &str, body: &Value) -> Check {
    let tmpl = CheckTemplate::new("discord_bot", CheckGroup::Core, "Discord Bot")
        .with_path(health_endpoint(base));
    if let Some(providers) = body.get("providers").and_then(Value::as_array) {
        let total = providers.len();
        let mut connected = Vec::new();
        let mut disconnected = Vec::new();
        for provider in providers {
            let Some(name) = provider.get("name").and_then(Value::as_str) else {
                continue;
            };
            if provider.get("connected").and_then(Value::as_bool) == Some(true) {
                connected.push(name);
            } else {
                disconnected.push(name);
            }
        }
        let overall = body
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let all_connected = total > 0 && connected.len() == total;
        if all_connected && overall == "healthy" {
            let actual = format!("{total}/{total} connected");
            return tmpl
                .ok(format!("{actual} — {}", connected.join(", ")))
                .with_expected_actual("all registered providers connected", actual);
        }
        let next_steps = || {
            vec![
                format!("tail -n 200 {}", dcserver_log_hint()),
                "agentdesk doctor --fix".to_string(),
            ]
        };
        if total == 0 {
            return tmpl
                .warn(
                    format!("no providers registered in unified health payload — {base}"),
                    "dcserver may not have registered providers yet. Check startup logs and bot token configuration.",
                )
                .with_expected_actual("provider registry populated", "providers=0")
                .with_next_steps(next_steps());
        }
        let mut observation = health::degraded_reasons(body);
        if all_connected && let Ok(reasons) = &mut observation {
            reasons.retain(|reason| reason.subsystem == "provider_runtime");
            if !reasons.is_empty() {
                let detail = Check::reason_summary(reasons);
                return tmpl
                    .warn(
                        format!("overall={overall}, connected={total}/{total}; {detail}"),
                        "All providers are connected; check degraded reasons instead of token/offline guidance.",
                    )
                    .with_severity(highest_reason_severity(reasons))
                    .with_degraded_reasons(reasons)
                    .with_path(health_detail_endpoint(base))
                    .with_expected_actual("all providers connected and no provider degraded reasons", detail);
            }
        }
        let offline = if disconnected.is_empty() {
            "-".to_string()
        } else {
            disconnected.join(", ")
        };
        let actual = format!(
            "overall={overall}, connected={}/{total}, offline={offline}",
            connected.len()
        );
        let detail = match observation {
            Err(issue) => format!("{actual}; reasons={}", issue.describe()),
            Ok(_) => actual.clone(),
        };
        return tmpl
            .warn(
                detail,
                "Check Discord tokens, gateway connection status, and dcserver stdout logs for offline providers.",
            )
            .with_subsystem("provider_runtime")
            .with_security_exposure(SecurityExposure::OperationalMetadata)
            .with_expected_actual("all registered providers connected", actual)
            .with_next_steps(next_steps());
    }

    let ok = body.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let db = body.get("db").and_then(Value::as_bool).unwrap_or(false);
    if ok && db {
        tmpl.warn(
            format!("standalone health only — provider status unavailable at {base}"),
            "The server responds, but the Discord provider health registry is empty. Check if running in standalone mode.",
        )
        .with_expected_actual("unified provider registry available", "standalone health payload only")
        .with_next_steps(vec![
            format!("curl -s {}", health_endpoint(base)),
            format!("tail -n 200 {}", dcserver_log_hint()),
        ])
    } else {
        tmpl.fail(
            format!("server unhealthy or provider data missing: ok={ok} db={db}"),
            "Discord provider initialization may have failed even if the server is running. Check dcserver stdout logs.",
        )
        .with_expected_actual("healthy server with provider registry", format!("ok={ok} db={db}"))
        .with_next_steps(vec![
            "agentdesk doctor --fix".to_string(),
            format!("tail -n 200 {}", dcserver_log_hint()),
        ])
    }
}

pub(super) fn check_discord_bot(snapshot: &HealthSnapshot) -> Check {
    match snapshot.body.as_ref() {
        Some(body) => discord_bot_check_from_health(&snapshot.base, body),
        None => CheckTemplate::new("discord_bot", CheckGroup::Core, "Discord Bot")
            .fail(
                format!(
                    "unreachable ({})",
                    snapshot.error.as_deref().unwrap_or("unknown error")
                ),
                "Ensure dcserver is running and /api/health is reachable.",
            )
            .with_path(health_endpoint(&snapshot.base))
            .with_expected_actual("reachable health endpoint", "health endpoint unreachable")
            .with_next_steps(vec![
                "agentdesk doctor --fix".to_string(),
                format!("curl -s {}", health_endpoint(&snapshot.base)),
            ]),
    }
}

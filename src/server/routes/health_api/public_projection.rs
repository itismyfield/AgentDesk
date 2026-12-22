//! What the UNAUTHENTICATED `/api/health` body is allowed to carry.
//!
//! `super::public_health_json` is an explicit allowlist; the disclosure decisions it
//! delegates (provider-id redaction and relay abstentions) live here.

use serde_json::Value;

use super::dashboard_response::{
    PublicE2eCells, PublicHealthSummary, PublicTestIdentity, PublicTestInstance,
};
use crate::services::discord::health::{PROVIDER_BARE_REASONS, PROVIDER_COUNTED_REASONS};

fn withdrawn_relays(json: &Value, field: &str) -> Vec<String> {
    json.get(field)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// Applied TUI gateway restriction per provider as `<id>:<runtime_role>:<complete|incomplete>:<n>`,
/// the role evidence readiness needs; a report of this node's state, not a copy of the config.
fn tui_output_gateway_channels(json: &Value) -> Vec<String> {
    let supported = crate::services::provider::supported_provider_ids();
    let providers = json.get("providers").and_then(serde_json::Value::as_array);
    providers
        .into_iter()
        .flatten()
        .filter_map(|provider| {
            let channels = provider.get("tui_output_gateway_channels")?.as_u64()?;
            let name = provider.get("name")?.as_str()?;
            let role = provider.get("runtime_role")?.as_str()?;
            if !supported.contains(&name) || role.contains(':') {
                return None;
            }
            let complete = provider.get("runtime_state_complete") == Some(&true.into());
            let state = if complete { "complete" } else { "incomplete" };
            Some(format!("{name}:{role}:{state}:{channels}"))
        })
        .collect()
}

/// Expose the fixed native boot refusal code for supported providers and discard error details.
/// Parse probe suffixes from the right because operator-controlled names may contain `:`.
///
/// Keep exact supported IDs, known probe reasons, and their optional numeric counts.
/// Unknown or malformed reasons fall back to `provider:unsupported`.
fn sanitize_provider_reason(rest: &str, supported: &[&str]) -> String {
    if let Some((name, reason)) = rest.split_once(':')
        && supported.contains(&name)
        && let Some(detail) = reason.strip_prefix("native_boot_refused:")
        && !detail.is_empty()
    {
        return format!("provider:{name}:native_boot_refused");
    }

    let segments: Vec<&str> = rest.split(':').collect();
    // Counted reason: `<name...> : <keyword> : <digits>`.
    if segments.len() >= 3 {
        let count = segments[segments.len() - 1];
        let keyword = segments[segments.len() - 2];
        if !count.is_empty()
            && count.bytes().all(|b| b.is_ascii_digit())
            && PROVIDER_COUNTED_REASONS.contains(&keyword)
        {
            let name = segments[..segments.len() - 2].join(":");
            let reason = format!("{keyword}:{count}");
            return sanitized_provider_reason(&name, &reason, supported);
        }
    }
    // Bare reason: `<name...> : <keyword>`.
    if segments.len() >= 2 {
        let keyword = segments[segments.len() - 1];
        if PROVIDER_BARE_REASONS.contains(&keyword) {
            let name = segments[..segments.len() - 1].join(":");
            return sanitized_provider_reason(&name, keyword, supported);
        }
    }
    // Unknown / malformed shape: drop everything after `provider:` (fail closed).
    "provider:unsupported".to_string()
}

fn sanitized_provider_reason(name: &str, reason: &str, supported: &[&str]) -> String {
    if supported.contains(&name) {
        format!("provider:{name}:{reason}")
    } else {
        format!("provider:unsupported:{reason}")
    }
}

/// Redact operator-chosen provider ids (legacy `Unsupported(_)` values, which can be
/// hostnames) from `degraded_reasons` before they reach the unauthenticated body.
/// `/api/health/detail` keeps them verbatim. The rewrite is 1:1, so
/// `degraded <=> non-empty` still holds.
fn sanitize_public_degraded_reasons(reasons: Value) -> Vec<Value> {
    let Value::Array(items) = reasons else {
        return Vec::new();
    };
    let supported = crate::services::provider::supported_provider_ids();
    items
        .into_iter()
        .map(|item| {
            let Some(reason) = item.as_str() else {
                return item;
            };
            match reason.strip_prefix("provider:") {
                Some(rest) => serde_json::Value::String(sanitize_provider_reason(rest, &supported)),
                None => serde_json::Value::String(reason.to_string()),
            }
        })
        .collect()
}

fn e2e_cells_summary(cells: &Value) -> PublicE2eCells {
    let mut alarm_kinds = std::collections::BTreeMap::new();
    for alarm in cells["alarms"].as_array().into_iter().flatten() {
        if let Some(kind) = alarm["kind"].as_str() {
            *alarm_kinds.entry(kind.to_owned()).or_insert(0) += 1;
        }
    }
    PublicE2eCells {
        alarm_count: alarm_kinds.values().sum(),
        alarm_kinds,
        gateway_only_channel_count: cells["gateway_only_channels"]
            .as_array()
            .map_or(0, Vec::len),
    }
}

pub(super) fn public_health_projection(json: &Value) -> PublicHealthSummary {
    use crate::services::discord::health::role_expected::{
        ROLE_EXPECTED_REASONS_FIELD, STANDBY_EXPECTED_FIELD,
    };
    let text = |name: &str| json.get(name).and_then(Value::as_str).map(str::to_owned);
    let flag = |name: &str| json.get(name).and_then(Value::as_bool);
    let db = flag("db").unwrap_or(false);
    let server_up = flag("server_up").unwrap_or(db);
    let status = text("status").unwrap_or_else(|| "unknown".to_string());
    let degraded = status != "healthy";
    PublicHealthSummary {
        ok: !degraded,
        status,
        version: text("version").unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string()),
        db,
        dashboard: flag("dashboard").unwrap_or(false),
        server_up,
        fully_recovered: flag("fully_recovered").unwrap_or(server_up),
        cluster_standby: flag("cluster_standby").unwrap_or(false),
        runtime_profile: text("runtime_profile"),
        modules: json["modules"].clone(),
        dashboard_required: flag("dashboard_required"),
        degraded,
        degraded_reasons: sanitize_public_degraded_reasons(json["degraded_reasons"].clone()),
        expired_relay_ledgers: withdrawn_relays(json, "expired_relay_ledgers"),
        idle_unobserved_relays: withdrawn_relays(json, "idle_unobserved_relays"),
        delivery_record_rollout: json.get("delivery_record_rollout").cloned(),
        release_source: json.get("release_source").cloned(),
        intake_routing: json.get("intake_routing").cloned(),
        tui_output_gateway_channels: tui_output_gateway_channels(json),
        e2e_cells: json.get("e2e_cells").map(e2e_cells_summary),
        standby_expected: flag(STANDBY_EXPECTED_FIELD).filter(|flag| *flag),
        role_expected_reasons: json
            .get(ROLE_EXPECTED_REASONS_FIELD)
            .cloned()
            .map(sanitize_public_degraded_reasons),
        test_instance: project_test_instance(
            json,
            crate::config::test_instance::lifecycle::admitted_identity_count(),
        ),
    }
}

fn project_test_instance(json: &Value, expected: Option<usize>) -> Option<PublicTestInstance> {
    let expected = expected?;
    let witness = json.get("test_instance")?;
    if witness["schema"] != 1 || witness["live_ready"] != false {
        return None;
    }
    let identities = witness["identities"].as_array()?;
    if identities.len() != expected {
        return None;
    }
    let identities = identities
        .iter()
        .map(|identity| {
            Some(PublicTestIdentity {
                name: identity["name"].as_str()?.to_owned(),
                application_id: identity["application_id"].as_str()?.to_owned(),
                device: identity["device"].as_u64()?,
                inode: identity["inode"].as_u64()?,
                size: identity["size"].as_u64()?,
                mtime_ns: identity["mtime_ns"].as_u64()?,
                ctime_ns: identity["ctime_ns"].as_u64()?,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(PublicTestInstance {
        schema: 1,
        instance_id: witness["instance_id"].as_str()?.to_owned(),
        head: witness["head"].as_str()?.to_owned(),
        pid: witness["pid"].as_u64()?,
        binary_sha256: witness["binary_sha256"].as_str()?.to_owned(),
        nonce: witness["nonce"].as_str()?.to_owned(),
        port: witness["port"].as_u64()?,
        identities,
        live_ready: false,
    })
}

#[cfg(all(test, unix))]
#[path = "tui_output_readiness_tests.rs"]
mod tui_output_readiness_tests;

#[cfg(test)]
#[path = "test_instance_projection_tests.rs"]
mod test_instance_projection_tests;

#[cfg(test)]
mod provider_reason_contract_tests {
    use super::sanitize_provider_reason;
    use crate::services::discord::health::{PROVIDER_BARE_REASONS, PROVIDER_COUNTED_REASONS};

    #[test]
    fn public_health_keeps_every_provider_probe_reason() {
        let supported = ["claude"];
        for reason in PROVIDER_BARE_REASONS {
            let raw = format!("claude:{reason}");
            assert_eq!(
                sanitize_provider_reason(&raw, &supported),
                format!("provider:claude:{reason}"),
                "{reason}"
            );
        }
        for reason in PROVIDER_COUNTED_REASONS {
            let raw = format!("claude:{reason}:3");
            assert_eq!(
                sanitize_provider_reason(&raw, &supported),
                format!("provider:claude:{reason}:3"),
                "{reason}"
            );
        }
    }
}

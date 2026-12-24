//! Runtime-profile health projection and gateway standby semantics.
use super::*;

pub(super) fn attach_runtime_profile(json: &mut serde_json::Value, config: &crate::config::Config) {
    json["runtime_profile"] = serde_json::json!(config.cluster.runtime_profile);
    json["modules"] = serde_json::json!(config.cluster.runtime_profile.modules());
    json["dashboard_required"] =
        serde_json::json!(config.cluster.runtime_profile.modules().dashboard);
    json["herdr"] = herdr_health(config);
}

pub(crate) fn herdr_health(config: &crate::config::Config) -> serde_json::Value {
    use crate::config::session_hosts::{BootSessionHosts, with_boot, with_boot_migration};
    fn channel_endpoints(boot: &BootSessionHosts) -> std::collections::BTreeMap<u64, &str> {
        boot.channels()
            .iter()
            .map(|(id, endpoint)| (*id, endpoint.key.as_str()))
            .collect()
    }

    with_boot_migration(|metadata| {
        let view = |boot: &BootSessionHosts| {
            let channels: Vec<String> = boot.channels().keys().map(u64::to_string).collect();
            let admission = match channels.is_empty() {
                true => "not_evaluated".to_string(),
                false => match crate::services::herdr_admission::check() {
                    Ok(()) => "open".to_string(),
                    Err(cause) => format!("stopped({})", cause.as_str()),
                },
            };
            let mut endpoints = serde_json::Map::new();
            for (key, endpoint) in &boot.config().herdr.endpoints {
                let node = endpoint.execution_node.trim();
                let local = boot.local_node() == Some(node);
                let mut entry = serde_json::json!({"node": node, "local": local});
                entry["mode"] = "user_default".into();
                entry["socket"] = endpoint.socket_path.to_string_lossy().into_owned().into();
                entry["policy"] = crate::services::session_host::policy::diagnostics::snapshot(
                    &endpoint.socket_path,
                );
                endpoints.insert(key.clone(), entry);
            }
            let mut view = serde_json::json!({
                "configured_channels": channels,
                "channel_endpoints": channel_endpoints(boot),
                "admission": admission,
                "endpoints": endpoints,
                "restart_required": metadata.map_or(boot.config() != &config.session_hosts, |m| m.restart_required(config)),
            });
            if let Some(metadata) = metadata
                && let Some(migration) = metadata.migration()
            {
                let candidate = metadata.candidate();
                view["migration_refused"] =
                    (migration.reason == "session_hosts_migration_refused").into();
                view["migration"] = serde_json::json!(migration);
                view["candidate"] = serde_json::json!(candidate.config());
                view["candidate_channels"] = serde_json::json!(channel_endpoints(candidate));
                view["applied"] = serde_json::json!(boot.config());
            }
            attach_local_herdr(&mut view);
            view
        };
        with_boot(|boot| match boot {
            Some(boot) => view(boot),
            None => view(&BootSessionHosts::default()),
        })
    })
}

/// The restart reconnect's latest counts and the held inputs it counted, only on a node with a
/// local endpoint; nothing is read here.
fn attach_local_herdr(view: &mut serde_json::Value) {
    #[cfg(unix)]
    if let Some((counts, holds)) = crate::services::discord::herdr_reconnect_health() {
        view["reconnect"] = serde_json::json!(counts);
        view["input_holds"] = match holds {
            Some(Ok(held)) => held.into(),
            Some(Err(_)) => "unreadable".into(),
            None => "not_counted_yet".into(),
        };
    }
    #[cfg(not(unix))]
    let _ = view;
}

pub(super) async fn cluster_standby_without_gateway(
    state: &AppState,
    server_up: bool,
    degraded_reasons: &[serde_json::Value],
) -> bool {
    if !server_up
        || !state.config.cluster.enabled
        || !state.config.cluster.runtime_profile.modules().gateway
    {
        return false;
    }
    if !degraded_reasons
        .iter()
        .any(|reason| reason.as_str() == Some("no_providers_registered"))
    {
        return false;
    }
    let instance_id = state
        .config
        .cluster
        .instance_id
        .as_deref()
        .unwrap_or("")
        .trim();
    if instance_id.is_empty() {
        return false;
    }
    health_diagnostics::is_recent_cluster_worker(
        state.pg_pool_ref(),
        instance_id,
        state.config.cluster.lease_ttl_secs,
    )
    .await
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::config::session_hosts::{force_for_test, with_boot};
    use crate::services::herdr_admission::{Admission, force_for_test as force_admission};

    fn herdr(config: &crate::config::Config) -> serde_json::Value {
        let mut health = json!({});
        super::attach_runtime_profile(&mut health, config);
        health["herdr"].take()
    }

    #[test]
    fn health_exposes_user_default_proof_refusal_without_server_or_file_io() {
        use crate::services::session_host::policy::{ProofCache, Unverified, diagnostics};
        let _hosts = force_for_test(Some("worker"), &[(41, "worker")]);
        diagnostics::record(
            std::path::Path::new("/adk/herdr/agentdesk.sock"),
            &ProofCache::default(),
            &Err(Unverified::Identity),
        );
        let mut live = crate::config::Config::default();
        live.session_hosts = with_boot(|b| b.unwrap().config().clone());
        let view = herdr(&live);
        let endpoint = &view["endpoints"]["worker-endpoint"];
        assert_eq!(endpoint["mode"], "user_default");
        assert_eq!(
            endpoint["policy"]["next_restart_ready"], false,
            "health_user_default_refusal_is_not_readiness_contract"
        );
        assert_eq!(endpoint["policy"]["startup_proof"], "unknown");
        assert!(
            endpoint["policy"]["reason"]
                .as_str()
                .unwrap()
                .contains("Identity")
        );
    }

    // The health body shows the boot section as booted: nothing configured reads no admission,
    // a configured node shows its stopped switch and endpoints, and a live edit needs a restart.
    #[test]
    fn health_projects_the_boot_session_hosts_and_admission() {
        let live = crate::config::Config::default();
        let _empty = force_for_test(None, &[]);
        let quiet = json!({"configured_channels": [], "channel_endpoints": {}, "admission": "not_evaluated",
            "endpoints": {}, "restart_required": false});
        assert_eq!(herdr(&live), quiet);

        let _hosts = force_for_test(Some("mac-mini"), &[(41, "mac-mini"), (42, "mac-book")]);
        let _off = force_admission(Admission::new(false, None));
        let mut booted = live.clone();
        booted.session_hosts = with_boot(|boot| boot.unwrap().config().clone());
        let endpoint = |node: &str, local: bool| {
            json!({
                "node": node, "local": local, "mode": "user_default",
                "socket": "/adk/herdr/agentdesk.sock",
                "policy": crate::services::session_host::policy::diagnostics::snapshot(
                    std::path::Path::new("/adk/herdr/agentdesk.sock")
                ),
            })
        };
        let mut expected = json!({"configured_channels": ["41", "42"], "admission": "stopped(env)",
            "channel_endpoints": {"41": "mac-mini-endpoint", "42": "mac-book-endpoint"},
            "endpoints": {"mac-book-endpoint": endpoint("mac-book", false),
                "mac-mini-endpoint": endpoint("mac-mini", true)},
            "restart_required": false});
        assert_eq!(herdr(&booted), expected);
        expected["restart_required"] = json!(true);
        assert_eq!(
            herdr(&live),
            expected,
            "the live section differs from the booted one"
        );
    }

    #[test]
    fn herdr_health_publishes_resolved_default_and_explicit_channel_bindings() {
        let live = serde_json::from_value(json!({
            "server": {}, "cluster": {"instance_id": "observer"},
            "agents": [{"id": "fixture", "name": "fixture", "channels": {
                "claude": {"id": "41", "runtime": "tui"}, "codex": {"id": "42", "runtime": "tui"}
            }}],
            "session_hosts": {"herdr": {
                "endpoints": {
                    "book-user": {"mode": "user_default", "execution_node": "book"},
                    "mini-user": {"mode": "user_default", "execution_node": "mini"}
                },
                "default_endpoint": "book-user", "channels": {"42": "mini-user"}
            }}
        }))
        .unwrap();
        let _hosts = crate::config::session_hosts::force_config_for_test(&live);
        assert_eq!(
            herdr(&live)["channel_endpoints"],
            json!({"41": "book-user", "42": "mini-user"})
        );
    }

    // A local endpoint adds the latest restart reconnect counts and the held inputs that pass
    // counted, never read here; without one the projection above stays as it was.
    #[cfg(unix)]
    #[test]
    fn health_counts_reconnects_and_held_inputs_only_with_a_local_endpoint() {
        use crate::services::session_host::herdr_socket_rig_tests::HerdrRig;
        let _root = crate::config::TestRuntimeRootGuard::new();
        let live = crate::config::Config::default();
        let _hosts = force_for_test(Some("mac-mini"), &[]);
        assert_eq!(herdr(&live).get("reconnect"), None);
        let holds = crate::config::runtime_root()
            .unwrap()
            .join("runtime/herdr_input_holds");
        std::fs::create_dir_all(&holds).unwrap();
        std::fs::write(holds.join("n1"), "2026-10-05T07:00:00+00:00").unwrap();

        let rig = HerdrRig::start();
        let _registry = rig.registry_on_this_thread();
        let health = herdr(&live);
        let none = json!({"channels": 0, "published": 0, "withheld": 0, "unknown": 0,
            "pending": 0});
        let uncounted = json!("not_counted_yet");
        assert_eq!(
            (&health["reconnect"], &health["input_holds"]),
            (&none, &uncounted)
        );
    }
}

use super::*;

pub(super) fn attach_runtime_profile(json: &mut serde_json::Value, config: &crate::config::Config) {
    json["runtime_profile"] = serde_json::json!(config.cluster.runtime_profile);
    json["modules"] = serde_json::json!(config.cluster.runtime_profile.modules());
    json["dashboard_required"] =
        serde_json::json!(config.cluster.runtime_profile.modules().dashboard);
    json["session_hosts"] = hosts_health(config);
}

#[cfg(unix)]
pub(super) async fn attach_session_cores(json: &mut serde_json::Value) {
    const CONNECT_WAIT: std::time::Duration = std::time::Duration::from_millis(500);
    for core in crate::config::session_hosts::local_cores() {
        let connect = tokio::net::UnixStream::connect(&core.socket_path);
        let connected = matches!(tokio::time::timeout(CONNECT_WAIT, connect).await, Ok(Ok(_)));
        let state = ["unreachable", "reachable"][usize::from(connected)];
        json["session_cores"][format!("{}/{}", core.host.label(), core.key)] = state.into();
    }
}

fn hosts_health(config: &crate::config::Config) -> serde_json::Value {
    use crate::config::session_hosts::{BootSessionHosts, with_boot, with_boot_migration};

    with_boot_migration(|metadata| {
        let view = |boot: &BootSessionHosts| {
            let channel_endpoints = boot.channel_endpoints();
            let channels: Vec<String> = channel_endpoints.keys().map(u64::to_string).collect();
            let admission = match channels.is_empty() {
                true => "not_evaluated".to_string(),
                false => match crate::services::hosted_admission::check() {
                    Ok(()) => "open".to_string(),
                    Err(cause) => format!("stopped({})", cause.as_str()),
                },
            };
            let mut view = serde_json::json!({
                "configured_channels": channels,
                "channel_endpoints": channel_endpoints,
                "admission": admission,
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
                view["candidate_channels"] = serde_json::json!(candidate.channel_endpoints());
                view["applied"] = serde_json::json!(boot.config());
            }
            attach_reconnect(&mut view);
            view
        };
        with_boot(|boot| match boot {
            Some(boot) => view(boot),
            None => view(&BootSessionHosts::default()),
        })
    })
}

fn attach_reconnect(view: &mut serde_json::Value) {
    #[cfg(unix)]
    if let Some((counts, holds)) = crate::services::discord::session_reconnect_health() {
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

    use crate::config::session_hosts::force_for_test;
    use crate::services::hosted_admission::{Admission, force_for_test as force_admission};

    fn hosts(config: &crate::config::Config) -> serde_json::Value {
        let mut health = json!({});
        super::attach_runtime_profile(&mut health, config);
        health["session_hosts"].take()
    }

    #[test]
    fn health_publishes_resolved_default_and_explicit_channel_bindings() {
        let empty = crate::config::Config::default();
        let _empty = force_for_test(None, &[]);
        assert_eq!(
            hosts(&empty),
            json!({"configured_channels": [], "channel_endpoints": {},
                "admission": "not_evaluated", "restart_required": false})
        );
        let live = serde_json::from_value(json!({
            "server": {}, "cluster": {"instance_id": "observer"},
            "agents": [{"id": "fixture", "name": "fixture", "channels": {
                "claude": {"id": "41", "runtime": "tui"}, "codex": {"id": "42", "runtime": "tui"}
            }}],
            "session_hosts": {"rex": {
                "endpoints": {
                    "book-user": {"socket_path": std::env::temp_dir().join("book.sock"), "execution_node": "book"},
                    "mini-user": {"socket_path": std::env::temp_dir().join("mini.sock"), "execution_node": "mini"}
                },
                "default_endpoint": "book-user", "channels": {"42": "mini-user"}
            }}
        }))
        .unwrap();
        let _hosts = crate::config::session_hosts::force_config_for_test(&live);
        let _off = force_admission(Admission::new(false, None));
        let booted = hosts(&live);
        assert_eq!(booted["configured_channels"], json!(["41", "42"]));
        assert_eq!(booted["admission"], "stopped(env)");
        assert_eq!(booted["restart_required"], false);
        assert_eq!(hosts(&empty)["restart_required"], true);
        assert_eq!(
            booted["channel_endpoints"],
            json!({"41": "book-user", "42": "mini-user"})
        );
    }

    #[cfg(unix)]
    #[test]
    fn health_counts_reconnects_and_held_inputs_only_with_a_local_endpoint() {
        use crate::services::session_host::session_fixture_tests::SessionFixture;
        let _root = crate::config::TestRuntimeRootGuard::new();
        let live = crate::config::Config::default();
        let _hosts = force_for_test(Some("mac-mini"), &[]);
        assert_eq!(hosts(&live).get("reconnect"), None);
        let holds = crate::config::runtime_root()
            .unwrap()
            .join("runtime/herdr_input_holds");
        std::fs::create_dir_all(&holds).unwrap();
        std::fs::write(holds.join("n1"), "2026-10-05T07:00:00+00:00").unwrap();

        let rig = SessionFixture::start();
        let _registry = rig.register();
        let health = hosts(&live);
        let none = json!({"channels": 0, "published": 0, "withheld": 0, "unknown": 0,
            "pending": 0});
        let uncounted = json!("not_counted_yet");
        assert_eq!(
            (&health["reconnect"], &health["input_holds"]),
            (&none, &uncounted)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn health_names_each_local_hc_and_rex_endpoint_that_is_unreachable() {
        use crate::services::provider::ProviderKind;
        use crate::services::session_host::HostKind;
        use crate::services::session_host::registry::session_core_rig_tests::{
            FakeCore, boot_config,
        };
        let cores = async |path| {
            let mut body = super::super::tests::health_body(path, None).await;
            body["session_cores"].take()
        };
        let [hc, rex] = [HostKind::HerdrCore, HostKind::Rex].map(FakeCore::start);
        let at = ("mac-mini", "41", &ProviderKind::Codex);
        let mut config = boot_config(at, HostKind::HerdrCore, &[&hc, &rex]);
        let mut away = config.session_hosts.rex.endpoints["core"].clone();
        away.execution_node = "mac-book".into();
        (config.session_hosts.rex.endpoints).insert("away".into(), away);
        let _hosts = crate::config::session_hosts::force_config_for_test(&config);
        let both = json!({"hc/core": "reachable", "rex/core": "reachable"});
        assert_eq!(cores("/health/detail").await, both);
        std::fs::remove_file(rex.socket()).unwrap();
        let one = json!({"hc/core": "reachable", "rex/core": "unreachable"});
        assert_eq!(cores("/health/detail").await, one);
        hc.reachable(false);
        let none = json!({"hc/core": "unreachable", "rex/core": "unreachable"});
        assert_eq!(cores("/health/detail").await, none);
        assert_eq!(cores("/health").await, serde_json::Value::Null);
    }
}

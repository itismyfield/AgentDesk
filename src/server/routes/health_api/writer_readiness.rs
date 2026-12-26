use serde_json::{Value, json};

use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::session_host::thread_host::reattach_route;
use crate::services::tui_o::cutover::{
    self,
    intake_route::{self, IntakeRoute},
};
use crate::services::tui_o::writer::progress;

fn row(provider: &str, channel: u64, hold_reason: Option<&str>) -> Value {
    let pending = progress::read(channel).unwrap_or_default().notice_pending;
    json!({
        "provider": provider,
        "channel_id": channel.to_string(),
        "accepts": hold_reason.is_none(),
        "hold_reason": hold_reason,
        "notice_pending_count": pending.count,
        "notice_pending_oldest_age_secs": pending.oldest_since.map(|since| since.elapsed().as_secs()),
    })
}

pub(super) fn attach(
    body: &mut Value,
    detailed: bool,
    _agy_readiness: Option<&dyn Fn(u64) -> Result<(), &'static str>>,
) {
    if !detailed {
        return;
    }
    let rows = cutover::boot_ownership()
        .into_iter()
        .filter_map(|(channel, kind, candidate)| {
            let provider = match kind? {
                RuntimeHandoffKind::ClaudeTui => "claude",
                RuntimeHandoffKind::CodexTui => "codex",
                _ => return None,
            };
            let route = intake_route::route(provider, channel);
            let reason = match route {
                IntakeRoute::Gateway => None,
                IntakeRoute::Hold(reason) => Some(reason),
                IntakeRoute::Unselected => Some("channel is not owned by O".into()),
            };
            let mut row = row(provider, channel, reason.as_deref());
            if let Some(route) = reattach_route(channel) {
                let endpoint = route.endpoint;
                let local = crate::config::session_hosts::local_node();
                row["session_host"] = json!({
                    "engine": endpoint.host.label(), "endpoint": endpoint.key,
                    "node": endpoint.execution_node,
                    "local": local.map(|node| node == endpoint.execution_node),
                });
            }
            if provider == "claude"
                && let Some(reason) =
                    candidate.and_then(|candidate| candidate.late_adoption_reason())
            {
                row["adoption_reason"] = reason.into();
            }
            Some(row)
        })
        .collect::<Vec<_>>();
    #[cfg(unix)]
    let mut rows = rows;
    #[cfg(unix)]
    cutover::with_boot_channels(|boot| {
        if let Some(boot) = boot {
            rows.extend(boot.agy_channels().iter().map(|&channel| {
                let ready = _agy_readiness
                    .ok_or("Discord registry is unavailable")
                    .and_then(|readiness| readiness(channel));
                row("antigravity", channel, ready.err())
            }));
        }
    });
    body["tui_o_writer_readiness"] = rows.into();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::tui_o::cutover::test_override;

    #[cfg(unix)]
    #[tokio::test]
    async fn writer_readiness_reports_terminal_choice_over_boot_host() {
        use crate::services::provider::ProviderKind;
        use crate::services::session_host::registry::session_core_rig_tests::{
            FakeCore, boot_config,
        };
        use crate::services::session_host::{HostKind, thread_host};

        let [hc, rex] = [HostKind::HerdrCore, HostKind::Rex].map(FakeCore::start);
        let at = ("here", "7583291", &ProviderKind::Codex);
        let config = boot_config(at, HostKind::HerdrCore, &[&hc, &rex]);
        let _hosts = crate::config::session_hosts::force_config_for_test(&config);
        let _boot = test_override::force_channels(&[(7583291, RuntimeHandoffKind::CodexTui)]);
        thread_host::begin_switch(7583291, HostKind::Rex, None);
        let body = super::super::tests::health_body("/health/detail", None).await;
        thread_host::end_switch(7583291, false);
        assert_eq!(
            body["tui_o_writer_readiness"][0]["session_host"],
            json!({"engine":"rex", "endpoint":"core", "node":"here", "local":true})
        );
    }

    #[test]
    fn writer_readiness_projects_the_admission_result_per_boot_channel() {
        let channels = [
            (805601, RuntimeHandoffKind::ClaudeTui),
            (805602, RuntimeHandoffKind::CodexTui),
        ];
        let boot = test_override::force_channels(&channels);
        let mut body = json!({});
        let probe = intake_route::test_probe::answer_with(|channel| channel == 805601);
        attach(&mut body, true, None);
        drop((probe, boot));
        let rows = body["tui_o_writer_readiness"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0],
            json!({"provider":"claude", "channel_id":"805601", "accepts":true, "hold_reason":null,
                "notice_pending_count":0, "notice_pending_oldest_age_secs":null})
        );
        assert_eq!(rows[1]["provider"], "codex");
        assert_eq!(rows[1]["channel_id"], "805602");
        assert_eq!(rows[1]["accepts"], false);
        assert!(
            rows[1]["hold_reason"]
                .as_str()
                .unwrap()
                .contains("writer ready")
        );
    }

    #[test]
    fn writer_readiness_omits_unconfigured_channels_and_public_projection() {
        let boot = test_override::force_channels(&[]);
        let mut body = json!({});
        attach(&mut body, true, None);
        assert_eq!(body["tui_o_writer_readiness"], json!([]));
        let mut public = json!({});
        attach(&mut public, false, None);
        assert!(public.get("tui_o_writer_readiness").is_none());
        drop(boot);
    }

    #[cfg(unix)]
    #[test]
    fn writer_readiness_projects_acp_admission_in_detail_only() {
        use super::super::{
            db_deadline_tests::resource_regression_tests::rerun_alone, tests::health_body,
        };
        use crate::services::agy_acp::relay::steering_tests;
        use crate::services::discord::{
            health::{HealthRegistry, test_support::gateway_ready_for_tests},
            make_shared_data_for_tests_with_storage,
        };
        use crate::services::provider::ProviderKind;
        use crate::services::tui_o::{
            channel_policy::{Adoption, BootChannels},
            ownership,
            writer::agy_delivery::record_custody_scan,
        };
        use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
        use std::sync::{Arc, atomic::Ordering};

        if rerun_alone(concat!(
            module_path!(),
            "::writer_readiness_projects_acp_admission_in_detail_only"
        )) {
            return;
        }
        let root = crate::config::TestRuntimeRootGuard::new();
        let fixture = root.path().join("health-fixture.yaml");
        let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
            &fixture,
        );
        let _acp = steering_tests::enable();
        let (claude, codex, agy) = (829_701u64, 829_702u64, 829_703u64);
        let provider = ProviderKind::Antigravity;
        let _hosts = crate::config::session_hosts::force_for_test(
            Some("health-fixture"),
            &[(agy, "health-fixture")],
        );
        let config = serde_json::from_value(json!({
            "server": {},
            "agents": [{
                "id": "health-fixture",
                "name": "Health fixture",
                "channels": {
                    "claude": {"id": claude.to_string(), "runtime": "tui"},
                    "codex": {"id": codex.to_string(), "runtime": "tui"},
                    "antigravity": {"id": agy.to_string(), "runtime": "tui"}
                }
            }],
            "tui_o": {"writer": {"channels": [claude, codex, agy], "all_tui": false}}
        }))
        .unwrap();
        std::fs::write(&fixture, serde_yaml::to_string(&config).unwrap()).unwrap();
        let boot = BootChannels::validate(&config).unwrap();
        assert!(boot.agy_target(agy).is_some());
        let _boot = test_override::force_boot(boot.adopted(Adoption::Committed));
        let _probe = intake_route::test_probe::answer_with(move |channel| channel == claude);
        let gate = ownership::gate(provider.as_str());
        gate.acquired();

        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let pool = PgPoolOptions::new()
                    .min_connections(0)
                    .acquire_timeout(std::time::Duration::from_millis(100))
                    .connect_lazy_with(PgConnectOptions::new().socket(root.path()));
                let mut failures = Vec::new();
                for (case, owners, accepts) in [
                    ("initial_scan", Some(&[(Some(agy), true)][..]), false),
                    ("ready", Some(&[(Some(agy), true)][..]), true),
                    (
                        "owner_not_first",
                        Some(&[(Some(agy + 1), false), (Some(agy), true)][..]),
                        true,
                    ),
                    ("live_match_empty_allowed", Some(&[(None, true)][..]), true),
                    ("deadline_exceeded", Some(&[(Some(agy), true)][..]), false),
                    (
                        "gateway_without_context",
                        Some(&[(Some(agy), true)][..]),
                        false,
                    ),
                    (
                        "standby_with_peer_gateway",
                        Some(&[(Some(agy + 1), true), (Some(agy), true)][..]),
                        false,
                    ),
                    (
                        "dual_gateway_ambiguous_gate",
                        Some(&[(Some(agy + 1), true), (Some(agy), true)][..]),
                        false,
                    ),
                    ("no_pool", Some(&[(Some(agy), true)][..]), false),
                    ("reconciling", Some(&[(Some(agy), false)][..]), false),
                    ("restart_pending", Some(&[(Some(agy), true)][..]), false),
                    ("shutting_down", Some(&[(Some(agy), true)][..]), false),
                    ("missing", Some(&[][..]), false),
                    (
                        "ambiguous",
                        Some(&[(Some(agy), true), (Some(agy), true)][..]),
                        false,
                    ),
                    ("unbound", Some(&[(None, true)][..]), false),
                    ("standalone", None, false),
                    ("lost_epoch", Some(&[(Some(agy), true)][..]), false),
                ] {
                    if case == "ready" {
                        record_custody_scan(root.path(), [agy]);
                    }
                    if case == "lost_epoch" {
                        gate.lost();
                    }
                    let mut gateways = Vec::new();
                    let registry = if let Some(owners) = owners {
                        let registry = Arc::new(HealthRegistry::new());
                        for &(channel, reconciled) in owners {
                            let mut shared = make_shared_data_for_tests_with_storage(
                                (case != "no_pool").then(|| pool.clone()),
                            );
                            Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
                            shared.settings.write().await.allowed_channel_ids =
                                channel.into_iter().collect();
                            shared
                                .restart
                                .reconcile_done
                                .store(reconciled, Ordering::Release);
                            shared
                                .restart
                                .restart_pending
                                .store(case == "restart_pending", Ordering::Release);
                            shared
                                .restart
                                .shutting_down
                                .store(case == "shutting_down", Ordering::Release);
                            let name = provider.as_str().to_owned();
                            if (case == "owner_not_first" && channel != Some(agy))
                                || (case == "standby_with_peer_gateway" && channel == Some(agy))
                            {
                                registry.register_standby(name, shared).await;
                            } else {
                                if !matches!(case, "gateway_without_context" | "unbound") {
                                    gateways.push(
                                        gateway_ready_for_tests(&shared, &[channel.unwrap_or(agy)])
                                            .await,
                                    );
                                }
                                registry.register(name, shared).await;
                            }
                        }
                        Some(registry)
                    } else {
                        None
                    };
                    let detail = if case == "deadline_exceeded" {
                        use super::super::{db_deadline_tests, response};
                        let state =
                            db_deadline_tests::state(&pool, registry.clone(), Default::default());
                        let response = response::registry_response(
                            &state,
                            registry.as_deref().unwrap(),
                            true,
                            tokio::time::Instant::now(),
                            async { response::RegistrySnapshot::Injected(json!({})) },
                        )
                        .await;
                        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                            .await
                            .unwrap();
                        serde_json::from_slice(&body).unwrap()
                    } else {
                        health_body("/health/detail", registry.clone()).await
                    };
                    let rows = detail["tui_o_writer_readiness"].as_array().unwrap();
                    assert_eq!(rows.len(), 3, "{case}: {rows:?}");
                    assert_eq!(
                        rows[0],
                        json!({"provider": "claude", "channel_id": claude.to_string(),
                            "accepts": true, "hold_reason": null, "notice_pending_count": 0,
                            "notice_pending_oldest_age_secs": null}),
                        "{case}"
                    );
                    assert_eq!(rows[1]["provider"], "codex", "{case}");
                    assert_eq!(rows[1]["channel_id"], codex.to_string(), "{case}");
                    assert_eq!(rows[1]["accepts"], false, "{case}");
                    let row = &rows[2];
                    assert_eq!(row["provider"], "antigravity", "{case}");
                    assert_eq!(row["channel_id"], agy.to_string(), "{case}");

                    assert_eq!(row["notice_pending_count"], 0, "{case}");
                    assert_eq!(row["notice_pending_oldest_age_secs"], Value::Null, "{case}");
                    let reason = &row["hold_reason"];
                    let valid_reason = if accepts {
                        reason == &Value::Null
                    } else {
                        reason.as_str().is_some_and(|value| !value.is_empty())
                    };
                    if row["accepts"] != accepts || !valid_reason {
                        failures.push(format!("{case}: expected accepts={accepts}, got {row}"));
                    }

                    let public = health_body("/health", registry).await;
                    assert!(public.get("tui_o_writer_readiness").is_none(), "{case}");
                }
                assert!(failures.is_empty(), "{}", failures.join("\n"));
            });
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn writer_readiness_reports_current_late_adoption_reason() {
        use crate::services::discord::krx_tui_o_test_host::host_start_support::TestIo;
        use crate::services::tui_o::shadow::{self, ShadowProvider};
        use crate::services::tui_o::writer::{host::HostIo, late_adopt, test_support::Harness};
        use crate::services::tui_prompt_dedupe::binding_events as p5;

        let channels = [(865701, RuntimeHandoffKind::ClaudeTui)];
        let _boot = test_override::force_candidates(&channels);
        let _probe = intake_route::test_probe::answer_with(|_| false);
        let (channel, _, candidate) = cutover::boot_ownership().pop().unwrap();
        let candidate = candidate.unwrap();
        assert!(candidate.defer_for_test(channel));

        let harness = Harness::new();
        let io = TestIo::for_late_adoption(&harness);
        let provider = ShadowProvider::Claude;
        let root = harness._runtime.path();
        let transcript = root.join("bound.jsonl");
        std::fs::write(&transcript, b"").unwrap();
        let source = shadow::binding_reader::source_id_for("s1", &transcript).unwrap();
        let event = p5::BindingEvent {
            seq: 1,
            channel_id: channel,
            provider: "claude".into(),
            tmux_session: "tmux".into(),
            execution_nonce: None,
            old: None,
            new: p5::BindingTarget::Source(source),
            cause: p5::BindingCause::Startup,
            parent_hint: None,
            evidence: p5::BindingEvidence {
                hook_event: Some("SessionStart".into()),
                received_at: chrono::Utc::now(),
            },
            committed_at: chrono::Utc::now(),
        };
        let dir = root.join(p5::BINDING_EVENTS_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        let mut line = serde_json::to_vec(&event).unwrap();
        line.push(b'\n');
        std::fs::write(dir.join(format!("{channel}.log")), line).unwrap();
        p5::set_test_root(Some(root));
        let log = io.bindings(channel, provider);
        harness.gate.acquired();
        {
            let mut attempt = std::pin::pin!(late_adopt::activate(
                &*io,
                channel,
                provider,
                &harness.store,
                &*log,
                &candidate,
                &harness.gate,
            ));
            assert!(futures::poll!(&mut attempt).is_pending());
        }

        let mut detail = json!({});
        attach(&mut detail, true, None);
        assert_eq!(
            detail["tui_o_writer_readiness"][0]["adoption_reason"],
            "no unique transcript bound since the floor"
        );
        let mut public = json!({});
        attach(&mut public, false, None);
        assert!(public.get("tui_o_writer_readiness").is_none());

        {
            let _replacement = test_override::force_candidates(&channels);
            attach(&mut detail, true, None);
            assert!(
                detail["tui_o_writer_readiness"][0]
                    .get("adoption_reason")
                    .is_none()
            );
        }
        assert!(candidate.confirm_store_for_test());
        attach(&mut detail, true, None);
        assert!(
            detail["tui_o_writer_readiness"][0]
                .get("adoption_reason")
                .is_none()
        );
    }
}

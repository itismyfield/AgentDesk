//! Runtime-validation tests that drive root boot and the KE audit loader, moved out of KRX config.

use crate::config::runtime_validation_fixtures::{REMOVED, ResetHosting, fixture, write_config};
use crate::services::provider::ProviderKind;
use crate::services::provider_hosting;

#[test]
fn final_boot_boundary_rejects_retired_before_installing_mirrors() {
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _lock = provider_hosting::TEST_CONFIG_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _reset = ResetHosting;
    provider_hosting::install_provider_hosting_config(&fixture(Some("tui"), false, "claude"));
    let before = provider_hosting::resolve_provider_session_selection(&ProviderKind::Claude);
    let config = fixture(Some("claude_e"), false, "claude");
    let error = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(crate::bootstrap::prepare_and_install_boot_snapshots(
            &config, None,
        ))
        .unwrap_err();
    assert!(format!("{error:#}").contains(REMOVED), "{error:#}");
    assert_eq!(
        provider_hosting::resolve_provider_session_selection(&ProviderKind::Claude),
        before
    );
}

#[test]
fn runtime_audit_load_preserves_removed_runtime_cause() {
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    for explicit in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = if explicit {
            dir.path().join("config.yaml")
        } else {
            crate::runtime_layout::config_file_path(dir.path())
        };
        let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            dir.path(),
        );
        let _config = if explicit {
            crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "AGENTDESK_CONFIG",
                &path,
            )
        } else {
            crate::config::TestEnvVarGuard::remove_after_shared_test_env_lock("AGENTDESK_CONFIG")
        };
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        write_config(&path, &fixture(Some("claude-e"), false, "claude"));
        let error = match crate::services::discord_config_audit::load_runtime_config(dir.path()) {
            Err(error) => error,
            Ok(_) => panic!("runtime config load accepted a removed runtime"),
        };
        assert!(error.contains(REMOVED), "{error}");
    }
}

#[test]
fn cluster_value_config_preserves_yaml_contract() {
    use crate::config::{
        ClusterBlackoutWindowConfig, ClusterConfig, ClusterDispatchRoutingConfig, ClusterNodeConfig,
    };

    let yaml = r#"
nodes:
  worker:
    max_concurrent_dispatches: 3
blackout_windows:
  worker:
    - start: "22:00"
      end: "06:00"
dispatch_routing:
  default_preferred_labels: [worker]
"#;
    let config: ClusterConfig = serde_yaml::from_str(yaml).unwrap();
    assert_eq!(
        config.nodes["worker"],
        ClusterNodeConfig {
            max_concurrent_dispatches: Some(3),
            trusted_forward_origin: None,
            allow_private_forwarding: false,
            allow_insecure_http_forwarding: false,
        }
    );
    assert_eq!(
        config.blackout_windows["worker"],
        [ClusterBlackoutWindowConfig {
            start: "22:00".into(),
            end: "06:00".into(),
            reason: None,
        }]
    );
    assert_eq!(
        config.dispatch_routing,
        ClusterDispatchRoutingConfig {
            default_preferred_labels: vec!["worker".into()],
            opt_out_dispatch_types: Vec::new(),
            constraints: vec!["noop".into()],
            wait_timeout_secs: None,
            wake_interval_secs: 30,
        }
    );

    let serialized = serde_yaml::to_string(&config).unwrap();
    let output: serde_yaml::Value = serde_yaml::from_str(&serialized).unwrap();
    assert!(
        output["nodes"]["worker"]
            .get("trusted_forward_origin")
            .is_none()
    );
    assert!(
        output["blackout_windows"]["worker"][0]
            .get("reason")
            .is_none()
    );
    let input: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
    assert_eq!(output["dispatch_routing"], input["dispatch_routing"]);
    assert_eq!(
        serde_yaml::from_str::<ClusterConfig>(&serialized).unwrap(),
        config
    );
    assert_eq!(
        std::any::type_name::<ClusterDispatchRoutingConfig>(),
        "adk_runtime::config::cluster_types::ClusterDispatchRoutingConfig"
    );
}

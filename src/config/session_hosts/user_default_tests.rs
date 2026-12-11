use super::*;

#[test]
fn idle_cleanup_threshold_is_shared() {
    use std::time::Duration;

    use crate::config::session_hosts::{force_config_for_test, idle_cleanup_threshold};

    for (configured, expected) in [(None, 360), (Some(90), 90), (Some(0), 0)] {
        let mut raw = serde_json::json!({"server": {}});
        if let Some(minutes) = configured {
            raw["session_hosts"] =
                serde_json::json!({"herdr": {"idle_workspace_minutes": minutes}});
        }
        let config = serde_json::from_value(raw).unwrap();
        let _boot = force_config_for_test(&config);
        let threshold = idle_cleanup_threshold();
        assert_eq!(threshold.idle_for(), Duration::from_secs(expected * 60));
        assert_eq!(threshold.minutes(), expected);
    }
}

fn config(node: &str) -> Config {
    serde_json::from_value(serde_json::json!({
        "server": {},
        "cluster": { "instance_id": node },
        "session_hosts": {"herdr": {"endpoints": {"user": {
            "mode": "user_default", "execution_node": "worker"
        }}}}
    }))
    .unwrap()
}

#[test]
fn user_default_resolves_only_the_execution_users_socket() {
    let mut gateway = config("gateway");
    let consulted = std::cell::Cell::new(false);
    resolve(&mut gateway, || {
        consulted.set(true);
        Some("/gateway-home".into())
    })
    .unwrap();
    assert!(
        !consulted.get(),
        "remote_default_never_reads_gateway_home_contract"
    );
    assert!(
        gateway.session_hosts.herdr.endpoints["user"]
            .socket_path
            .as_os_str()
            .is_empty(),
        "remote_user_default_socket_stays_logical_contract"
    );
    let mut worker = config("worker");
    // An absolute execution-user HOME takes a drive prefix on Windows.
    let home = if cfg!(windows) {
        "C:/execution-user"
    } else {
        "/execution-user"
    };
    resolve(&mut worker, || Some(home.into())).unwrap();
    assert_eq!(
        worker.session_hosts.herdr.endpoints["user"].socket_path,
        PathBuf::from(home).join(".config/herdr/herdr.sock"),
        "execution_user_home_socket_contract"
    );
    assert_eq!(
        worker.session_hosts.herdr.endpoints["user"].herdr_session,
        "default"
    );
    assert!(resolve(&mut config("worker"), || Some("relative".into())).is_err());
}

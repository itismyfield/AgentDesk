use super::*;

#[test]
fn idle_cleanup_threshold_is_shared() {
    use crate::config::session_hosts::idle_cleanup_threshold;
    use std::time::Duration;

    crate::config::snapshot_reader_support::isolated(|| {
        for (configured, expected) in [
            (None, 90),
            (Some(120), 120),
            (Some(0), 0),
            (Some(u64::MAX), u64::MAX),
        ] {
            let mut raw = serde_json::json!({"server": {}});
            if let Some(minutes) = configured {
                raw["session_idle"] = serde_json::json!({"close_minutes": minutes});
            }
            let config = serde_json::from_value(raw).unwrap();
            crate::config_live_reload::install(config);
            let threshold = idle_cleanup_threshold();
            assert_eq!(
                threshold.idle_for(),
                Duration::from_secs(expected.saturating_mul(60))
            );
            assert_eq!(threshold.minutes(), expected);
        }
    });
}

#[test]
fn idle_thresholds_follow_validated_reload_without_reinstalling_hosts() {
    use crate::config::SessionIdleConfig;
    use crate::config::session_hosts::{force_config_for_test, idle_cleanup_threshold};
    use crate::services::tui_input::human_frame::history::v2::transcript_evidence::{
        auto_clear_expired_at, expired_at,
    };
    use std::time::{Duration, SystemTime};

    crate::config::snapshot_reader_support::isolated(|| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("idle.yaml");
        std::fs::write(&path, "server: {}\n").unwrap();
        let config = crate::config::load_from_path(&path).unwrap();
        let _boot = force_config_for_test(&config);
        crate::config_live_reload::install(config);
        let threshold = || SessionIdleConfig::current().auto_clear_after();
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(10 * 86400);
        let hour = Duration::from_secs(3600);
        assert_eq!(idle_cleanup_threshold().minutes(), 90);
        assert_eq!(threshold(), hour * 48);
        assert!(!auto_clear_expired_at(now - hour * 48, now, threshold()));
        assert!(!auto_clear_expired_at(now - hour * 2, now, threshold()));
        std::fs::write(
            &path,
            "server: {}\nsession_idle: {close_minutes: 5, auto_clear_hours: 1}\n",
        )
        .unwrap();
        assert_eq!(
            crate::config_live_reload::reload_from_path(&path),
            crate::config_live_reload::ReloadOutcome::Applied {
                restart_required: Vec::new()
            }
        );
        assert_eq!(
            idle_cleanup_threshold().idle_for(),
            Duration::from_secs(300)
        );
        assert_eq!(threshold(), hour);
        assert!(auto_clear_expired_at(now - hour * 2, now, threshold()));
        assert!(!auto_clear_expired_at(now - hour, now, threshold()));
        assert!(!auto_clear_expired_at(now + hour, now, threshold()));
        assert!(!expired_at(now - hour * 168, now));
        assert!(expired_at(now - hour * 169, now));
        std::fs::write(
            &path,
            format!(
                "server: {{}}\nsession_idle: {{close_minutes: 0, auto_clear_hours: {}}}\n",
                u64::MAX
            ),
        )
        .unwrap();
        assert_eq!(
            crate::config_live_reload::reload_from_path(&path),
            crate::config_live_reload::ReloadOutcome::Applied {
                restart_required: Vec::new()
            }
        );
        assert_eq!(idle_cleanup_threshold().idle_for(), Duration::ZERO);
        assert_eq!(threshold(), Duration::from_secs(u64::MAX));
    });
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

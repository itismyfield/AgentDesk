use super::*;

#[test]
fn idle_cleanup_threshold_is_shared() {
    use std::fs;
    use std::time::{Duration, SystemTime};

    use crate::config::snapshot_reader_support::{Fixture, isolated};
    use crate::config_live_reload::{ReloadOutcome, reload_from_path};
    use crate::services::tui_input::human_frame::history::v2::transcript_evidence::{
        auto_clear_expired_at, expired_at,
    };

    isolated(|| {
        let fixture = Fixture::new();
        let now = SystemTime::now();
        let check = |minutes: u64, hours: u64| {
            let policy = crate::services::session_host::operation_policy::HOSTED_IDLE_POLICY;
            assert_eq!((policy.minimum_idle_minutes)(), minutes);
            assert_eq!(
                crate::config::session_idle().close_after(),
                Duration::from_secs(minutes * 60)
            );
            let boundary = now - Duration::from_secs(hours * 3600);
            assert!(!auto_clear_expired_at(boundary, now));
            assert!(auto_clear_expired_at(
                boundary - Duration::from_secs(1),
                now
            ));
            assert!(!auto_clear_expired_at(now, boundary));
            assert!(!expired_at(boundary - Duration::from_secs(1), now));
        };
        let reload = || {
            assert_eq!(
                reload_from_path(&fixture.path),
                ReloadOutcome::Applied {
                    restart_required: vec![]
                }
            );
        };
        check(90, 48);
        fixture.install(
            "{}",
            "session_idle: {close_minutes: 25, new_session_hours: 1}",
        );
        check(90, 48);
        reload();
        check(25, 1);

        let invalid = "server: {}\nsession_idle: {new_session_hours: -1}\nsession_hosts: {herdr: {idle_workspace_minutes: 0}}\n";
        fs::write(&fixture.path, invalid).unwrap();
        assert!(matches!(
            reload_from_path(&fixture.path),
            ReloadOutcome::Rejected { .. }
        ));
        assert_eq!(fs::read_to_string(&fixture.path).unwrap(), invalid);
        check(25, 1);
        fixture.write("{}");
        reload();
        check(90, 48);

        let original = "server: {}\nextra: 'kept' # untouched\nsession_hosts:\n  herdr:\n    idle_workspace_minutes: 17\n";
        fs::write(&fixture.path, original).unwrap();
        assert_eq!(
            crate::config::load_graceful().session_idle.close_minutes,
            17
        );
        let saved = fs::read_to_string(&fixture.path).unwrap();
        assert!(saved.contains("extra: 'kept' # untouched"));
        assert!(!saved.contains("idle_workspace_minutes"));
        fixture.reload();
        check(17, 48);
        assert_eq!(fs::read_to_string(&fixture.path).unwrap(), saved);

        for (legacy, idle, expected) in [
            ("0", "new_session_hours: 1", 0),
            ("17", "close_minutes: 42, new_session_hours: 1", 42),
            ("null", "new_session_hours: 1", 90),
        ] {
            let yaml = format!(
                "server: {{}}\nsession_hosts: {{herdr: {{idle_workspace_minutes: {legacy}}}}}\nsession_idle: {{{idle}}}\n"
            );
            fs::write(&fixture.path, yaml).unwrap();
            fixture.reload();
            check(expected, 1);
            assert!(
                !fs::read_to_string(&fixture.path)
                    .unwrap()
                    .contains("idle_workspace_minutes")
            );
        }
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

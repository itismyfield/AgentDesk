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
                reload_from_path(
                    &fixture.path,
                    crate::services::tui_o::channel_policy::writer_boot
                ),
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
            reload_from_path(
                &fixture.path,
                crate::services::tui_o::channel_policy::writer_boot
            ),
            ReloadOutcome::Rejected { .. }
        ));
        assert_eq!(fs::read_to_string(&fixture.path).unwrap(), invalid);
        check(25, 1);
        fixture.write("{}");
        reload();
        check(90, 48);

        let original = "server: {}\nextra: 'kept' # untouched\nsession_hosts:\n  herdr:\n    idle_workspace_minutes: 17\n";
        fs::write(&fixture.path, original).unwrap();
        fixture.reload();
        check(90, 48);
        assert_eq!(fs::read_to_string(&fixture.path).unwrap(), original);
    });
}

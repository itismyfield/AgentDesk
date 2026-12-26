use super::*;
use std::os::unix::ffi::OsStringExt;
use std::process::Command;

#[test]
fn s1_tail_setting_is_exact_and_frozen_on_first_read() {
    const NAME: &str = "services::discord::turn_presence::activity::tail::switch_tests::s1_tail_setting_is_exact_and_frozen_on_first_read";
    if let Some(expected) = std::env::var_os("ADK_S1_SWITCH_CHILD") {
        let expected = expected == "1";
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let pools = super::super::tests::exercise_tail_switch_entry_order(
                    expected,
                    std::env::var_os("ADK_S1_SUPERVISOR_FIRST").is_some(),
                )
                .await;
                assert_fixture_disconnected(pools).await;
            });
        assert_eq!(enabled(), expected);
        // SAFETY: this exact test runs alone in an isolated child process.
        unsafe {
            std::env::set_var("ADK_TURN_PRESENCE_TAIL", if expected { "0" } else { "1" });
        }
        assert_eq!(enabled(), expected, "the setting changed without a restart");
        return;
    }
    for (value, expected, supervisor_first) in [
        (None, true, false),
        (Some(std::ffi::OsString::from_vec(vec![0xff])), true, true),
        (Some(" NO ".into()), false, false),
        (Some("0".into()), false, true),
    ] {
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", NAME, "--nocapture"])
            .env("ADK_S1_SWITCH_CHILD", if expected { "1" } else { "0" })
            .env_remove("TMUX")
            .env_remove("TMUX_PANE");
        if let Some(value) = &value {
            child.env("ADK_TURN_PRESENCE_TAIL", value);
        } else {
            child.env_remove("ADK_TURN_PRESENCE_TAIL");
        }
        if supervisor_first {
            child.env("ADK_S1_SUPERVISOR_FIRST", "1");
        } else {
            child.env_remove("ADK_S1_SUPERVISOR_FIRST");
        }
        let output = child.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed; 0 failed"),
            "tail={value:?}, supervisor_first={supervisor_first}: {stdout}\n{}",
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

async fn assert_fixture_disconnected(pools: [sqlx::PgPool; 2]) {
    let names = pools.map(|pool| {
        let name = pool.connect_options().get_database().unwrap().to_owned();
        assert!(pool.is_closed(), "{name} fixture pool was not closed");
        assert_eq!(pool.size(), 0, "{name} fixture pool was not drained");
        name
    });
    let admin = crate::db::postgres::connect_test_pool(
        &crate::db::dispatch_test_db::postgres_admin_database_url(),
        "tail switch fixture cleanup",
    )
    .await
    .unwrap();
    let remaining: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity WHERE datname::text = ANY($1::text[])",
    )
    .bind(names.as_slice())
    .fetch_one(&admin)
    .await
    .unwrap();
    admin.close().await;
    assert_eq!(
        remaining, 0,
        "tail switch fixture sessions survived cleanup"
    );
}

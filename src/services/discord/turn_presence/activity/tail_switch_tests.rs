use super::*;
use std::os::unix::ffi::OsStringExt;
use std::process::Command;

#[test]
fn s1_tail_setting_is_exact_and_frozen_on_first_read() {
    const NAME: &str = "services::discord::turn_presence::activity::tail::switch_tests::s1_tail_setting_is_exact_and_frozen_on_first_read";
    if let Some(expected) = std::env::var_os("ADK_S1_SWITCH_CHILD") {
        let expected = expected == "1";
        super::super::tests::exercise_tail_switch_entry_order(
            expected,
            std::env::var_os("ADK_S1_SUPERVISOR_FIRST").is_some(),
        );
        assert_eq!(enabled(), expected);
        // SAFETY: this exact test runs alone in an isolated child process.
        unsafe {
            std::env::set_var("ADK_TURN_PRESENCE_TAIL", if expected { "0" } else { "1" });
        }
        assert_eq!(enabled(), expected, "the setting changed without a restart");
        return;
    }
    for (value, expected) in [
        (None, true),
        (Some("1".into()), true),
        (Some("0".into()), false),
        (Some(" NO ".into()), false),
        (Some("Off".into()), false),
        (Some("".into()), true),
        (Some("invalid".into()), true),
        (Some("true".into()), true),
        (Some(" 1".into()), true),
        (Some(std::ffi::OsString::from_vec(vec![0xff])), true),
    ] {
        for supervisor_first in [false, true] {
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
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"));
        }
    }
}

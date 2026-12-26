use super::*;
use crate::services::provider::cancel_token_claude_interrupt::HERDR_SETTLEMENT_OVERRIDE;
use crate::services::provider::herdr_before_start::InputPhase;
#[test]
fn coldstop_claude_closed_never_begins_input_or_mutation() {
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    let owner = HostedOwner {
        provider: "claude".into(),
        discord_token_hash: "hash".into(),
        channel_id: "911".into(),
        logical_key: "AgentDesk-claude-coldinput".into(),
        owner_node: "node".into(),
        runtime_root: "root".into(),
    };
    for kind in ["fresh", "pending", "bound"] {
        let token = CancelToken::new();
        let state = token.prepare_herdr_interrupt(ProviderKind::Claude, &owner);
        state
            .user_stop
            .store(true, std::sync::atomic::Ordering::Release);
        let calls = std::cell::Cell::new(0);
        let run = observed_input(
            Some(&token),
            || {
                calls.set(calls.get() + 1);
                HerdrTurnStart::at_end_of(kind, Path::new("missing"), None)
            },
            || {
                calls.set(calls.get() + 1);
                InputRun::Applied
            },
        )
        .unwrap();
        assert!(matches!(run, HerdrInputRun::Closed));
        assert_eq!(calls.get(), 0);
        assert!(not_held(kind).is_ok());
    }
    for (run, untouched) in [
        (
            InputRun::Refused(crate::services::claude_tui::host_input::InputRefusal::Unknown),
            true,
        ),
        (InputRun::Cancelled { confirmed: 0 }, true),
        (
            InputRun::Indeterminate {
                confirmed: 0,
                cause: crate::services::claude_tui::host_input::StopCause::Send(
                    "unclear paste".to_string().into(),
                ),
            },
            false,
        ),
    ] {
        let token = CancelToken::new();
        let state = token.prepare_herdr_interrupt(ProviderKind::Claude, &owner);
        observed_input(
            Some(&token),
            || HerdrTurnStart::at_end_of("nonce", Path::new("missing"), None),
            || run,
        )
        .unwrap();
        assert_eq!(
            state.submission.lock().unwrap().phase,
            if untouched {
                InputPhase::FinishedUntouched
            } else {
                InputPhase::MayHaveWritten
            }
        );
    }
    HERDR_SETTLEMENT_OVERRIDE.set(false);
    let token = CancelToken::new();
    let state = token.prepare_herdr_interrupt(ProviderKind::Claude, &owner);
    state
        .user_stop
        .store(true, std::sync::atomic::Ordering::Release);
    assert!(matches!(
        observed_input(
            Some(&token),
            || panic!("off does not record start"),
            || InputRun::Applied
        )
        .unwrap(),
        HerdrInputRun::Ran(InputRun::Applied)
    ));
    HERDR_SETTLEMENT_OVERRIDE.set(true);
}

#[test]
fn a_fresh_writer_sends_no_key_once_a_stop_took_its_gate() {
    use crate::services::claude_tui::{host_input::run_herdr, input::TuiInputAction};
    use crate::services::provider::cancel_token_claude_interrupt::StopCancel;
    use crate::services::session_host::herdr_socket_rig_tests::HerdrRig;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    for stop_at_pin in [true, false] {
        let rig = HerdrRig::start();
        let idle = rig.idle_codex();
        let _registry = rig.registry_on_this_thread();
        let _admission = crate::services::herdr_admission::force_for_test(
            crate::services::herdr_admission::Admission::new(
                true,
                Some(idle.root.path().join("absent-admission-stop")),
            ),
        );
        let target = crate::services::session_host::herdr_endpoints()
            .target(&idle.row)
            .unwrap();
        let token = Arc::new(CancelToken::new());
        let first_key = token.native_stop.first_key();
        first_key.arm();
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = {
            let token = token.clone();
            let stopped = stopped.clone();
            move || {
                if !stopped.swap(true, Ordering::AcqRel) {
                    assert!(matches!(
                        StopCancel::decide(Some(token.clone()), "!stop".into()),
                        StopCancel::Published(_)
                    ));
                }
            }
        };
        if stop_at_pin {
            rig.on_witness(stop.clone());
        }
        let result = run_herdr(
            &target,
            &[
                TuiInputAction::Literal("first original".into()),
                TuiInputAction::Enter,
            ],
            Some(&token),
        );
        if stop_at_pin {
            assert!(stopped.load(Ordering::Acquire));
            assert_eq!(result, InputRun::Cancelled { confirmed: 0 });
            assert!(rig.sends().is_empty());
            assert!(first_key.stopped_before_key());
            assert!(!first_key.write_for_test());
        } else {
            assert_eq!(result, InputRun::Applied);
            stop();
            let sends = rig.sends();
            assert_eq!(sends.len(), 2);
            assert_eq!(sends[0]["text"], "first original");
            assert_eq!(sends[1]["keys"], serde_json::json!(["enter"]));
            assert!(first_key.may_have_written() && !first_key.stopped_before_key());
        }
    }
}

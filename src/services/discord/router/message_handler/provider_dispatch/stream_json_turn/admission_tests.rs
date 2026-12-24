use crate::services::provider::ProviderKind;
use crate::services::turn_host::{ExecutionMode, HerdrRefusal, TurnHost, for_key};

const CHANNEL: u64 = 41;

#[tokio::test]
async fn agy_channel_without_a_recorded_writer_refuses_instead_of_printing() {
    let _hosts = crate::config::session_hosts::force_for_test(Some("home"), &[]);
    let agy = ProviderKind::Antigravity;
    let host = for_key(None, &agy, CHANNEL, None, true, ExecutionMode::NonTerminal).await;
    assert!(
        matches!(host, TurnHost::Refused(HerdrRefusal::ProviderUnsupported { provider }) if provider == agy.as_str())
    );
    let dispatch = for_key(None, &agy, CHANNEL, None, false, ExecutionMode::NonTerminal).await;
    if cfg!(unix) {
        assert!(matches!(dispatch, TurnHost::StreamJson));
    } else {
        assert!(matches!(
            dispatch,
            TurnHost::Refused(HerdrRefusal::ProviderUnsupported { .. })
        ));
    }
}

#[cfg(unix)]
#[test]
fn independent_dispatch_still_prints_but_channel_and_imessage_do_not() {
    use super::super::{ReplayStart, StreamingTurn, drive, execute};
    use crate::services::agent_protocol::StreamMessage;
    use std::os::unix::fs::PermissionsExt;

    let child = {
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        crate::services::discord::admin_host_guard::tests::api_child(concat!(
            module_path!(),
            "::independent_dispatch_still_prints_but_channel_and_imessage_do_not"
        ))
    };
    if !child {
        return;
    }
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let cli = root.path().join("agy");
    std::fs::write(&cli, r#"#!/bin/sh
case " $* " in
  *" --version "*) echo 'agy 1.0.0' ;;
  *" --print "*) echo '{"event":"result","status":"SUCCESS","conversation_id":"01234567-89ab-cdef-0123-456789abcdef","response":"printed"}' ;;
  *) exit 1 ;;
esac
"#).unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
    let _cli = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_AGY_PATH",
        &cli,
    );
    let tools = ["Read".to_owned()];
    let mut turn = StreamingTurn::test_fixture(
        None,
        &ProviderKind::Antigravity,
        &TurnHost::NonTerminal,
        CHANNEL,
        None,
        "hello",
    );
    turn.working_dir = root.path().to_str().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let refusal = HerdrRefusal::ProviderUnsupported {
        provider: turn.provider.as_str().into(),
    };
    assert_eq!(
        drive(turn.clone(), tx.clone()).unwrap_err(),
        refusal.to_string()
    );
    turn.host = &TurnHost::StreamJson;
    turn.agy_imessage = true;
    assert_eq!(
        execute(turn.clone(), ReplayStart::legacy(), tx.clone(), None).unwrap_err(),
        "agy iMessage turn cannot use another execution path"
    );
    assert!(rx.try_iter().next().is_none());

    turn.agy_imessage = false;
    turn.allowed_tools = &tools;
    assert_eq!(
        drive(turn.clone(), tx.clone()).unwrap_err(),
        "UnsupportedToolPolicy: Antigravity restricted tool policy is not proven"
    );
    turn.allowed_tools = &[];
    drive(turn, tx).unwrap();
    assert_eq!(
        rx.try_iter()
            .filter(
                |event| matches!(event, StreamMessage::Done { result, .. } if result == "printed")
            )
            .count(),
        1
    );
}

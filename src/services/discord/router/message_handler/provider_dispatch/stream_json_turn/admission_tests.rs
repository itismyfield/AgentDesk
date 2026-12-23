use super::*;
use crate::services::discord::inflight::InflightTurnState;

const DESTINATION: u64 = 41;
const PARENT: u64 = 42;
const MESSAGE: u64 = 43;

fn inflight(cancel: &CancelToken) -> InflightTurnState {
    let mut state = InflightTurnState::new(
        ProviderKind::Antigravity,
        DESTINATION,
        None,
        7,
        MESSAGE,
        0,
        "hello".into(),
        None,
        None,
        None,
        None,
        0,
    );
    state.logical_channel_id = Some(PARENT);
    state.turn_nonce = cancel.turn_nonce().map(str::to_owned);
    state.session_key = Some("discord:41".into());
    state
}

#[test]
fn only_the_exact_saved_discord_mailbox_claim_can_supply_the_input() {
    let cancel = CancelToken::new();
    let state = inflight(&cancel);
    let source = Some(MessageId::new(MESSAGE));
    assert!(AgyForeground::from_claim(source, true, &state, &cancel).is_some());
    assert!(AgyForeground::from_claim(None, true, &state, &cancel).is_none());
    assert!(
        AgyForeground::from_claim(Some(MessageId::new(MESSAGE + 1)), true, &state, &cancel)
            .is_none()
    );
    assert!(AgyForeground::from_claim(source, false, &state, &cancel).is_none());
    assert!(AgyForeground::from_claim(source, true, &state, &CancelToken::new()).is_none());
}

#[cfg(unix)]
fn human_turn(workdir: &std::path::Path) -> StreamingTurn<'_> {
    use crate::services::turn_host::TurnHost;
    let cancel = Arc::new(CancelToken::new());
    let input = AgyForeground::from_claim(
        Some(MessageId::new(MESSAGE)),
        true,
        &inflight(&cancel),
        &cancel,
    )
    .unwrap();
    StreamingTurn {
        #[cfg(unix)]
        native_context: None,
        pool: None,
        registration_origin: Some(false),
        agy_foreground: Some(input),
        shared: None,
        provider: &ProviderKind::Antigravity,
        prompt: "hello",
        session_id: None,
        working_dir: workdir.to_str().unwrap(),
        system_prompt: None,
        allowed_tools: &[],
        cancel,
        tmux_session_name: None,
        session_key: None,
        host: &TurnHost::NonTerminal,
        channel_id: DESTINATION,
        model: None,
        native_fast_mode: None,
        effort: None,
        codex_goals: None,
        compact_percent: None,
        compact_lower_bound_tokens: 0,
        compact_token_limit: None,
        dispatch_type: None,
        force_fresh: false,
    }
}

#[cfg(unix)]
#[test]
fn human_without_recorded_endpoint_completes_via_print() {
    use std::os::unix::fs::PermissionsExt;

    let child = {
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        crate::services::discord::admin_host_guard::tests::api_child(concat!(
            module_path!(),
            "::human_without_recorded_endpoint_completes_via_print"
        ))
    };
    if !child {
        return;
    }
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();

    let mut config = crate::config::Config::default();
    config.agy_acp.enabled = true;
    agy_acp::install(&config);
    {
        let _parent =
            crate::config::session_hosts::force_for_test(Some("home"), &[(PARENT, "home")]);
        let mut turn = human_turn(root.path());
        assert_eq!(
            execution_plan(StreamJsonDialectId::Agy, &turn).driver,
            Driver::Acp
        );
        turn.agy_foreground.as_mut().unwrap().logical_channel = DESTINATION;
        assert_eq!(
            execution_plan(StreamJsonDialectId::Agy, &turn).driver,
            Driver::Print
        );
    }
    let _hosts = crate::config::session_hosts::force_for_test(Some("home"), &[]);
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
    let (tx, rx) = std::sync::mpsc::channel();
    execute(StreamJsonDialectId::Agy, &human_turn(root.path()), tx).unwrap();
    assert!(
        rx.try_iter().any(
            |event| matches!(event, StreamMessage::Done { result, .. } if result == "printed")
        )
    );
}

#[cfg(unix)]
#[test]
fn disabled_acp_dispatch_keeps_legacy_contract_without_relay() {
    use crate::services::provider_auth_profile::ProviderAuthOverlay;
    use crate::services::stream_json_cli::policy::ToolPolicy;

    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let _hosts = crate::config::session_hosts::force_for_test(Some("home"), &[(PARENT, "home")]);
    let mut config = crate::config::Config::default();
    assert!(!config.agy_acp.enabled);
    agy_acp::install(&config);
    config.agy_acp.enabled = true;
    crate::config_live_reload::install(config);

    let workdir = tempfile::tempdir().unwrap();
    let runtime = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        runtime.path(),
    );
    let mut turn = human_turn(workdir.path());
    turn.agy_foreground.as_mut().unwrap().acp_launch = Some(agy_acp::lifecycle_tests::fake_launch(
        workdir.path(),
        "short",
    ));
    let request = ProviderTurnRequest {
        provider: ProviderKind::Antigravity,
        prompt: "hello".into(),
        system_prompt: None,
        tool_policy: ConfiguredToolPolicy::Explicit(ToolPolicy::ReadOnly),
        model: None,
        working_directory: workdir.path().into(),
        session: None,
        timeout: Duration::ZERO,
        cancel: Some(Arc::clone(&turn.cancel)),
        auth_overlay: ProviderAuthOverlay::default_for(ProviderKind::Antigravity),
    };
    // With the boot switch off the plan is `-p` with no relay, whatever the live config says.
    let planned = ExecutionPlan {
        driver: Driver::Print,
        recorded: None,
    };
    assert_eq!(execution_plan(StreamJsonDialectId::Agy, &turn), planned);
    let (tx, rx) = std::sync::mpsc::channel();
    let error = execute_request(StreamJsonDialectId::Agy, &turn, request, tx).unwrap_err();
    assert_eq!(
        error,
        "UnsupportedToolPolicy: Antigravity restricted tool policy is not proven"
    );
    assert!(!workdir.path().join("short.log").exists());
    assert!(
        !rx.try_iter()
            .any(|message| matches!(message, StreamMessage::Done { .. }))
    );
    assert!(runtime.path().read_dir().unwrap().next().is_none());
}

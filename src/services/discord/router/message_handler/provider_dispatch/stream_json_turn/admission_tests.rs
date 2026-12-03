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
    assert!(
        AgyForeground::from_claim(source, TurnKind::Foreground, true, &state, &cancel, true)
            .is_some()
    );
    assert!(
        AgyForeground::from_claim(None, TurnKind::Foreground, true, &state, &cancel, true)
            .is_none()
    );
    assert!(
        AgyForeground::from_claim(
            source,
            TurnKind::BackgroundTrigger,
            true,
            &state,
            &cancel,
            true
        )
        .is_none()
    );
    assert!(
        AgyForeground::from_claim(source, TurnKind::Foreground, false, &state, &cancel, true)
            .is_none()
    );
    assert!(
        AgyForeground::from_claim(
            source,
            TurnKind::Foreground,
            true,
            &state,
            &CancelToken::new(),
            true,
        )
        .is_none()
    );
}

#[tokio::test]
async fn http_claim_requires_a_saved_inflight_and_same_writer_seat() {
    use crate::services::imsg_reply::agy_input::{
        ClaimedInput, SELECTED_WRITER, WriterGate, WriterSelection, with_claim,
    };

    SELECTED_WRITER
        .scope(WriterGate::unready(DESTINATION), async {
            assert!(agy_input::selected(&ProviderKind::Antigravity, DESTINATION).is_some());
            assert!(agy_input::ready(&ProviderKind::Antigravity, DESTINATION).is_none());
        })
        .await;

    let root = tempfile::tempdir().unwrap();
    let selection = WriterSelection {
        root: root.path().to_path_buf(),
        destination: DESTINATION,
        logical_channel: PARENT,
        generation: NonZeroU64::MIN,
    };
    let source = ImessageSource::from_guid("p:0/GUID").unwrap();
    assert!(ImessageSource::from_guid(" ").is_none());
    let claim = ClaimedInput {
        selection: selection.clone(),
        source: source.clone(),
        guid: "p:0/GUID".into(),
        author: 7,
        message: MESSAGE,
    };
    let cancel = CancelToken::new();
    let mut state = inflight(&cancel);
    assert!(AgyForeground::from_http_claim(true, &state, &cancel, Some(PARENT)).is_none());
    SELECTED_WRITER
        .scope(
            WriterGate::ready(selection),
            with_claim(Some(claim), async {
                AgyForeground::stamp_http(&mut state);
                assert_eq!(state.input_origin_ids, ["p:0/GUID"]);
                assert_eq!(
                    state.agy_imessage_source_sha256.as_deref(),
                    Some(source.digest())
                );
                let proof = |saved, parent| {
                    AgyForeground::from_http_claim(saved, &state, &cancel, Some(parent))
                        .unwrap()
                        .imessage
                };
                assert_eq!(proof(true, PARENT), Ok(Some(source)));
                assert!(proof(false, PARENT).is_err());
                assert!(proof(true, PARENT + 1).is_err());
            }),
        )
        .await;
}

#[cfg(unix)]
#[test]
fn disabled_acp_dispatch_keeps_legacy_contract_without_relay() {
    use crate::services::provider_auth_profile::ProviderAuthOverlay;
    use crate::services::stream_json_cli::policy::ToolPolicy;
    use crate::services::turn_host::TurnHost;

    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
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
    let cancel = Arc::new(CancelToken::new());
    let mut input = AgyForeground::from_claim(
        Some(MessageId::new(MESSAGE)),
        TurnKind::Foreground,
        true,
        &inflight(&cancel),
        &cancel,
        true,
    )
    .unwrap();
    input.acp_launch = Some(agy_acp::lifecycle_tests::fake_launch(
        workdir.path(),
        "short",
    ));
    let turn = StreamingTurn {
        pool: None,
        registration_origin: Some(false),
        agy_foreground: Some(input),
        shared: None,
        provider: &ProviderKind::Antigravity,
        prompt: "hello",
        session_id: None,
        working_dir: workdir.path().to_str().unwrap(),
        system_prompt: None,
        allowed_tools: &[],
        cancel: Arc::clone(&cancel),
        codex_observation: None,
        tmux_session_name: None,
        teardown: None,
        host: &TurnHost::Tmux,
        channel_id: DESTINATION,
        model: None,
        native_fast_mode: None,
        effort: None,
        codex_goals: None,
        compact_percent: None,
        compact_lower_bound_tokens: 0,
        compact_token_limit: None,
        cache_ttl_minutes: None,
        dispatch_type: None,
        force_fresh: false,
        submission: None,
    };
    let request = ProviderTurnRequest {
        provider: ProviderKind::Antigravity,
        prompt: "hello".into(),
        system_prompt: None,
        tool_policy: ConfiguredToolPolicy::Explicit(ToolPolicy::ReadOnly),
        model: None,
        reasoning_effort: None,
        working_directory: workdir.path().into(),
        session: None,
        timeout: Duration::ZERO,
        cancel: Some(cancel),
        auth_overlay: ProviderAuthOverlay::default_for(ProviderKind::Antigravity),
    };
    // ① #8339 S1b: with the boot switch off the plan is `-p` with no recorded host, whatever the
    // live config says, so the legacy contract below is the turn's only path.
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

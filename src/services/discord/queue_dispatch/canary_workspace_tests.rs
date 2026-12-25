//! The canary without a core session keeps its queued input while its workspace is unusable.

use crate::services::codex_tui::canary::CANARY_CHANNEL;
use crate::services::codex_tui::canary::CANARY_TMUX;
use crate::services::discord::commands::control::codex_clear_relaunch_tests::CanaryFixture;
use crate::services::discord::queue_dispatch::canary_workspace::parked;
use crate::services::discord::{Arc, ChannelId, MessageId, ProviderKind, UserId};
use crate::services::turn_orchestrator::{Intervention, InterventionMode, QueueIdentity};

const ORIGINAL_MESSAGE: u64 = 900_000_000_084_769_002;

fn original(message: u64) -> Intervention {
    Intervention {
        author_id: UserId::new(7),
        author_is_bot: false,
        message_id: MessageId::new(message),
        queued_generation: 322,
        source_message_ids: vec![MessageId::new(message)],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: "original input".into(),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

// Publish a validated workspace edit after proving disk writes alone keep the old snapshot.
fn break_workspace(fixture: &CanaryFixture) {
    let config = crate::config::config_path::config_path_in(fixture.root.path());
    assert_eq!(config, fixture.root.path().join("config.yaml"));
    let yaml = std::fs::read_to_string(&config).unwrap();
    let workspace = serde_json::to_string(fixture.root.path()).unwrap();
    let missing = serde_json::to_string(&fixture.root.path().join("missing-workspace")).unwrap();
    assert!(yaml.contains(&workspace));
    std::fs::write(&config, yaml.replace(&workspace, &missing)).unwrap();
    assert_eq!(
        crate::services::discord::settings::resolve_workspace(ChannelId::new(CANARY_CHANNEL), None,),
        Some(fixture.root.path().display().to_string()),
        "an unvalidated disk edit keeps the last published workspace"
    );
    assert!(matches!(
        crate::config_live_reload::reload_from_path(&config),
        crate::config_live_reload::ReloadOutcome::Applied { .. }
    ));
}

#[tokio::test(flavor = "current_thread")]
async fn canary_without_core_session_and_unresolved_workspace_parks_original_pg() {
    let name = concat!(
        module_path!(),
        "::canary_without_core_session_and_unresolved_workspace_parks_original_pg"
    );
    if !crate::services::tui_o::cutover::test_override::in_empty_list_process(name)
        || !crate::services::discord::admin_host_guard::tests::api_child(
            name.split_once("::").unwrap().1,
        )
    {
        return;
    }
    let mut fixture = CanaryFixture::new().await;
    let api = crate::services::discord::admin_host_guard::tests::Recorder::start_with(Arc::new(
        |method, path| {
            (method == axum::http::Method::GET
                && path.ends_with(&format!("/channels/{CANARY_CHANNEL}")))
            .then(|| {
                serde_json::json!({
                    "id": CANARY_CHANNEL.to_string(), "type": 0,
                    "name": "adk-codex-tui-e2e", "guild_id": "42000",
                    "position": 0, "permission_overwrites": [], "nsfw": false,
                    "parent_id": null
                })
            })
        },
    ))
    .await;
    crate::services::discord::internal_api::init(api.port, None);
    Arc::get_mut(&mut fixture.shared).unwrap().api_port = api.port;
    let channel = ChannelId::new(CANARY_CHANNEL);
    fixture.shared.core.lock().await.sessions.remove(&channel);
    crate::services::session_backend::remove_process_session(CANARY_TMUX);
    {
        use crate::services::tmux_common as tc;
        let fence = tc::runtime_hint_fence::RuntimeHintFence::acquire(CANARY_TMUX).unwrap();
        crate::services::session_host::with_tmux_source_authority(CANARY_TMUX, |authority| {
            tc::cleanup_session_temp_files_under_source_authority(authority, CANARY_TMUX, &fence)
        })
        .unwrap();
    }
    let persistence = crate::services::discord::queue_persistence_context(
        &fixture.shared,
        &ProviderKind::Codex,
        channel,
    );
    let queued = fixture
        .shared
        .mailbox(channel)
        .enqueue(original(ORIGINAL_MESSAGE), persistence)
        .await;
    assert!(queued.enqueued);
    let identity = QueueIdentity::of(&original(ORIGINAL_MESSAGE));
    // The workspace directory disappears from config; intake could only answer with an error.
    break_workspace(&fixture);
    api.take();
    let deps = crate::services::discord::queue_io::transport::IntakeDeps {
        http: &api.http,
        cache: None,
        ctx_for_chained_dispatch: None,
        shared: &fixture.shared,
        token: "e51-isolated-test-bot",
    };
    assert_eq!(
        crate::services::discord::queue_dispatch::kickoff::kickoff_idle_queues_with_deps(
            &deps,
            &ProviderKind::Codex
        )
        .await,
        0
    );
    let retained = fixture.shared.mailbox(channel).snapshot().await;
    assert_eq!(retained.intervention_queue.len(), 1);
    assert_eq!(QueueIdentity::of(&retained.intervention_queue[0]), identity);
    let sent = api.take();
    assert!(
        !sent.iter().any(|call| call.contains("No active session")),
        "{sent:?}"
    );
}

/// Only the canary is held here: another Codex channel in the same state, a Claude canary, or a
/// canary with a core session or a usable workspace pass on to the existing intake path.
#[tokio::test(flavor = "current_thread")]
async fn workspace_hold_stays_on_the_sessionless_codex_canary_pg() {
    let fixture = CanaryFixture::new().await;
    let canary = ChannelId::new(CANARY_CHANNEL);
    let other = ChannelId::new(CANARY_CHANNEL + 7);
    let codex = ProviderKind::Codex;
    assert!(
        !parked(&fixture.shared, &codex, canary).await,
        "core session"
    );
    fixture.shared.core.lock().await.sessions.remove(&canary);
    assert!(
        !parked(&fixture.shared, &codex, canary).await,
        "usable workspace"
    );
    break_workspace(&fixture);
    assert!(
        !parked(&fixture.shared, &codex, other).await,
        "another channel"
    );
    let claude = ProviderKind::Claude;
    assert!(
        !parked(&fixture.shared, &claude, canary).await,
        "another provider"
    );
    assert!(parked(&fixture.shared, &codex, canary).await);
}

#[tokio::test(flavor = "current_thread")]
async fn restored_workspace_wakes_the_parked_canary_pg() {
    use crate::services::discord::{IdleQueueKickoffChannelOutcome, queue_io};
    let fixture = CanaryFixture::new().await;
    let canary = ChannelId::new(CANARY_CHANNEL);
    fixture.shared.core.lock().await.sessions.remove(&canary);
    break_workspace(&fixture);
    let _hub = crate::services::discord::pg_wakeup::listening_for_tests(
        fixture.shared.pg_pool.as_ref().unwrap(),
    )
    .await;
    let (kicked, mut kicks) = tokio::sync::mpsc::unbounded_channel();
    let _hook = queue_io::set_idle_queue_kick_hook_for_tests(Arc::new(move |_, _, at, _| {
        let kicked = kicked.clone();
        Box::pin(async move {
            if at == canary {
                let _ = kicked.send(());
            }
            Some(IdleQueueKickoffChannelOutcome::default())
        })
    }));
    assert!(parked(&fixture.shared, &ProviderKind::Codex, canary).await);
    std::fs::write(fixture.root.path().join("unrelated"), b"").unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(kicks.try_recv().is_err());
    std::fs::create_dir_all(fixture.root.path().join("missing-workspace")).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), kicks.recv())
        .await
        .expect("the restored workspace releases the canary's input");
}

use crate::services::codex_tui::canary::CANARY_CHANNEL;
use crate::services::codex_tui::canary::CANARY_TMUX;
use crate::services::discord::commands::control::codex_clear_relaunch_tests::CanaryFixture;
use crate::services::discord::queue_dispatch::canary_workspace::parked;
use crate::services::discord::{Arc, ChannelId, ProviderKind};
use crate::services::turn_orchestrator::PendingQueueItem;

const ORIGINAL_MESSAGE: u64 = 900_000_000_084_769_002;

fn original(channel: ChannelId, message: u64) -> PendingQueueItem {
    serde_json::from_value(serde_json::json!({
        "author_id":7,"message_id":message,"channel_id":channel.get(),
        "source_message_ids":[message],"queued_generation":322,"text":"original input"
    }))
    .unwrap()
}

async fn queue_original(fixture: &CanaryFixture, channel: ChannelId) {
    let mailbox = fixture.shared.mailbox(channel);
    mailbox
        .v2_ensure_channel(
            &fixture
                .shared
                .queue_persistence_context(&ProviderKind::Codex),
            channel,
        )
        .await
        .unwrap();
    mailbox
        .v2_admit_ticket(
            original(channel, ORIGINAL_MESSAGE),
            "canary-original".into(),
        )
        .await
        .unwrap();
}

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
        crate::config_live_reload::reload_from_path(
            &config,
            crate::services::tui_o::channel_policy::writer_boot
        ),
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
    {
        use crate::services::tmux_common as tc;
        let fence = tc::runtime_hint_fence::RuntimeHintFence::acquire(CANARY_TMUX).unwrap();
        crate::services::session_host::with_tmux_source_authority(CANARY_TMUX, |authority| {
            tc::cleanup_session_temp_files_under_source_authority(authority, CANARY_TMUX, &fence)
        })
        .unwrap();
    }
    queue_original(&fixture, channel).await;
    break_workspace(&fixture);
    api.take();
    crate::services::discord::queue_dispatch::kickoff::kickoff_idle_queues(
        &fixture.shared,
        &ProviderKind::Codex,
    )
    .await;
    let mailbox = fixture.shared.mailbox(channel);
    assert_eq!(mailbox.snapshot().await.queue_depth(), 1);
    let retained = mailbox
        .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items[0].clone()))
        .await
        .unwrap();
    let expected = original(channel, ORIGINAL_MESSAGE);
    assert_eq!(
        (
            retained.message_id,
            retained.source_message_ids,
            retained.queued_generation,
            retained.text
        ),
        (
            expected.message_id,
            expected.source_message_ids,
            expected.queued_generation,
            expected.text
        )
    );
    let sent = api.take();
    assert!(
        !sent.iter().any(|call| call.contains("No active session")),
        "{sent:?}"
    );
}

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
    use crate::services::discord::queue_io::cancel_backstop_test_support;
    let fixture = CanaryFixture::new().await;
    let canary = ChannelId::new(CANARY_CHANNEL);
    fixture.shared.core.lock().await.sessions.remove(&canary);
    break_workspace(&fixture);
    let _hub = crate::services::discord::pg_wakeup::listening_for_tests(
        fixture.shared.pg_pool.as_ref().unwrap(),
    )
    .await;
    queue_original(&fixture, canary).await;
    let (kicked, mut kicks) = tokio::sync::mpsc::unbounded_channel();
    let previous = cancel_backstop_test_support::set_owner_wake_for_tests(
        canary,
        Some(Arc::new(move || {
            let _ = kicked.send(());
        })),
    );
    assert!(parked(&fixture.shared, &ProviderKind::Codex, canary).await);
    std::fs::write(fixture.root.path().join("unrelated"), b"").unwrap();
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(500), kicks.recv())
            .await
            .is_err(),
        "unrelated writes must not wake the canary"
    );
    std::fs::create_dir_all(fixture.root.path().join("missing-workspace")).unwrap();
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(5), kicks.recv())
            .await
            .expect("the restored workspace releases the canary's input"),
        Some(())
    );
    cancel_backstop_test_support::set_owner_wake_for_tests(canary, previous);
}

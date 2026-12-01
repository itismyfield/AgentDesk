//! Restored input crosses the real readiness, intake, cold provider and hook boundaries.

use super::*;
use crate::services::turn_orchestrator::{
    ChannelMailboxRegistry, QueueIdentity, QueuePersistenceContext,
};
use std::sync::mpsc;

#[cfg(not(feature = "test-support"))]
pub(in crate::services::discord) mod auxiliary_tests;
#[cfg(feature = "test-support")]
pub mod auxiliary_tests;
#[cfg(not(feature = "test-support"))]
pub(in crate::services::discord) mod custody_tests;
#[cfg(feature = "test-support")]
pub mod custody_tests;
mod late_tests;
mod negative_tests;
#[cfg(test)]
mod source_boundary_tests;

#[derive(Clone, Copy, Debug)]
enum HistoricalMarker {
    Absent,
    ForeignIdentity,
    RenamedIdentity,
    MissingIdentity,
    OwnedMemory,
    OwnedBoot,
}

struct HoldHookReset;

impl Drop for HoldHookReset {
    fn drop(&mut self) {
        *crate::services::codex_tui::verified_hold::HOLD_ENTERED_FOR_TESTS
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = None;
    }
}

fn isolated(test: &str) -> bool {
    crate::services::tui_o::cutover::test_override::in_empty_list_process(test)
        && crate::services::discord::admin_host_guard::tests::api_child(
            test.split_once("::").unwrap().1,
        )
}

#[tokio::test(flavor = "current_thread")]
async fn absent_pin_restored_head_reaches_fresh_provider_pg() {
    let test = concat!(
        module_path!(),
        "::absent_pin_restored_head_reaches_fresh_provider_pg"
    );
    if isolated(test) {
        restored_head_reaches_provider(HistoricalMarker::Absent, true, true).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn disconnected_foreign_identity_queue_kickoff_starts_turn_pg() {
    if isolated(concat!(
        module_path!(),
        "::disconnected_foreign_identity_queue_kickoff_starts_turn_pg"
    )) {
        restored_head_reaches_provider(HistoricalMarker::ForeignIdentity, true, true).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn disconnected_renamed_identity_queue_kickoff_starts_turn_pg() {
    if isolated(concat!(
        module_path!(),
        "::disconnected_renamed_identity_queue_kickoff_starts_turn_pg"
    )) {
        restored_head_reaches_provider(HistoricalMarker::RenamedIdentity, true, true).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn canonical_missing_identity_queue_kickoff_starts_turn_pg() {
    if isolated(concat!(
        module_path!(),
        "::canonical_missing_identity_queue_kickoff_starts_turn_pg"
    )) {
        restored_head_reaches_provider(HistoricalMarker::MissingIdentity, true, true).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn owned_pin_memory_restored_head_reaches_fresh_provider_pg() {
    let test = concat!(
        module_path!(),
        "::owned_pin_memory_restored_head_reaches_fresh_provider_pg"
    );
    if isolated(test) {
        restored_head_reaches_provider(HistoricalMarker::OwnedMemory, true, true).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn owned_pin_boot_restored_head_reaches_fresh_provider_pg() {
    let test = concat!(
        module_path!(),
        "::owned_pin_boot_restored_head_reaches_fresh_provider_pg"
    );
    if isolated(test) {
        restored_head_reaches_provider(HistoricalMarker::OwnedBoot, true, true).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn absent_pin_warm_off_with_stale_session_reaches_fresh_provider_pg() {
    if isolated(concat!(
        module_path!(),
        "::absent_pin_warm_off_with_stale_session_reaches_fresh_provider_pg"
    )) {
        restored_head_reaches_provider(HistoricalMarker::Absent, false, true).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn absent_pin_warm_off_without_session_reaches_fresh_provider_pg() {
    if isolated(concat!(
        module_path!(),
        "::absent_pin_warm_off_without_session_reaches_fresh_provider_pg"
    )) {
        restored_head_reaches_provider(HistoricalMarker::Absent, false, false).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn absent_pin_warm_on_without_session_reaches_fresh_provider_pg() {
    if isolated(concat!(
        module_path!(),
        "::absent_pin_warm_on_without_session_reaches_fresh_provider_pg"
    )) {
        restored_head_reaches_provider(HistoricalMarker::Absent, true, false).await;
    }
}

async fn restore_disk_head(fixture: &mut CanaryFixture) -> QueueIdentity {
    let channel = serenity::ChannelId::new(CANARY_CHANNEL);
    clear_persist_failure_tests::seed_backlog(&fixture.shared, &ProviderKind::Codex, channel).await;
    let (disk, _) =
        crate::services::turn_orchestrator::test_support::load_channel_pending_queue_checked(
            &ProviderKind::Codex,
            &fixture.shared.token_hash,
            channel,
        )
        .expect("the seed must be a readable durable queue");
    assert_eq!(disk.len(), 1);
    let identity = QueueIdentity::of(&disk[0]);
    Arc::get_mut(&mut fixture.shared)
        .expect("fixture is not shared before kickoff")
        .mailboxes = ChannelMailboxRegistry::default();
    let mailbox = fixture.shared.mailbox(channel);
    assert!(mailbox.snapshot().await.intervention_queue.is_empty());
    let persistence =
        QueuePersistenceContext::new(&ProviderKind::Codex, &fixture.shared.token_hash, None);
    let restored = mailbox.hydrate_pending_queue_from_disk(persistence).await;
    assert!(restored.persistence_error.is_none(), "{restored:?}");
    assert_eq!(restored.absorbed, 1);
    let snapshot = mailbox.snapshot().await;
    assert_eq!(snapshot.intervention_queue.len(), 1);
    assert_eq!(QueueIdentity::of(&snapshot.intervention_queue[0]), identity);
    identity
}

async fn restored_head_reaches_provider(marker: HistoricalMarker, warm: bool, stale: bool) {
    restored_head_reaches_provider_with_capture(marker, warm, stale, None).await;
}

type CaptureEffect = fn(&CanaryFixture) -> Box<dyn FnOnce(bool) + Send>;

async fn restored_head_reaches_provider_with_capture(
    marker: HistoricalMarker,
    warm: bool,
    stale: bool,
    after_capture: Option<CaptureEffect>,
) {
    let mut fixture =
        CanaryFixture::build_with_host(0, CodexSourceMode::Verified, Some("b1-absent-test-host"))
            .await;
    if matches!(
        marker,
        HistoricalMarker::ForeignIdentity
            | HistoricalMarker::RenamedIdentity
            | HistoricalMarker::MissingIdentity
    ) {
        let hash = crate::utils::discord::discord_token_hash(TEST_BOT);
        let key = crate::services::discord::adk_session::build_namespaced_session_key(
            &hash,
            &ProviderKind::Codex,
            CANARY_TMUX,
        );
        sqlx::query("UPDATE sessions SET session_key = $1, discord_token_hash = $2 WHERE discord_token_hash = $3")
            .bind(key)
            .bind(&hash)
            .bind(&fixture.shared.token_hash)
            .execute(fixture.shared.pg_pool.as_ref().unwrap())
            .await
            .unwrap();
        Arc::get_mut(&mut fixture.shared).unwrap().token_hash = hash;
    }
    let _warm = fixture.warm_followup(warm);
    assert_eq!(
        crate::services::codex_tui::warm_followup::codex_tui_warm_followup_enabled(),
        warm
    );
    if !stale {
        fixture
            .shared
            .core
            .lock()
            .await
            .sessions
            .get_mut(&serenity::ChannelId::new(CANARY_CHANNEL))
            .unwrap()
            .session_id = None;
    }
    assert_eq!(fixture.context.host.as_deref(), Some("b1-absent-test-host"));
    assert_eq!(
        dedupe::binding_context::stable_host_identity(),
        fixture.context.host
    );
    let api = crate::services::discord::admin_host_guard::tests::Recorder::start_with(Arc::new(
        |method, path| {
            (method == axum::http::Method::GET
                && path.ends_with(&format!("/channels/{CANARY_CHANNEL}")))
            .then(|| {
                json!({
                    "id": CANARY_CHANNEL.to_string(), "type": 0,
                    "name": "adk-codex-tui-e2e", "guild_id": "42000", "position": 0,
                    "permission_overwrites": [], "nsfw": false, "parent_id": null
                })
            })
        },
    ))
    .await;
    crate::services::discord::internal_api::init(api.port, None);
    Arc::get_mut(&mut fixture.shared).unwrap().api_port = api.port;
    let _hook = crate::services::claude_tui::hook_server::publish_hook_endpoint(format!(
        "http://127.0.0.1:{}",
        api.port
    ));
    let _cli = fixture.cold_cli();
    let (request_tx, request_rx) = mpsc::channel();
    let capture_effect = after_capture.map(|effect| effect(&fixture));
    let _request_setup = crate::services::discord::codex_absence::test_setup::install(
        CANARY_CHANNEL,
        Box::new(move |_| {
            if let Some(effect) = capture_effect {
                crate::services::codex::actual_submit_tests::after_initial_absence_capture(effect);
            }
            let row = crate::services::discord::inflight::load_inflight_state_read_only_result(
                &ProviderKind::Codex,
                CANARY_CHANNEL,
            )
            .unwrap()
            .expect("actual provider entry must own its admitted inflight row");
            request_tx.send(row.session_id).unwrap();
            Box::new(())
        }),
    );
    let old_history = fs::read(fixture.history()).unwrap();
    let old_rollout = fixture
        .context
        .provider_root
        .as_ref()
        .unwrap()
        .join(format!("rollout-{NATIVE_ID}.jsonl"));
    let old_body = fs::read(&old_rollout).unwrap();
    let old_archive = PathBuf::from(&fixture.context.owner_runtime_root)
        .join("runtime/binding_evidence/codex")
        .join(format!("{}.json", fixture.context.execution_nonce));
    let old_archive_bytes = fs::read(&old_archive).unwrap();
    fixture.fake.mark_missing();
    fixture.alive.store(false, Ordering::SeqCst);
    crate::services::session_backend::remove_process_session(CANARY_TMUX);
    if matches!(
        marker,
        HistoricalMarker::Absent
            | HistoricalMarker::ForeignIdentity
            | HistoricalMarker::RenamedIdentity
            | HistoricalMarker::MissingIdentity
    ) {
        crate::services::tmux_common::cleanup_session_temp_files(CANARY_TMUX);
    } else {
        assert_eq!(
            dedupe::binding_context::observe_spawn_nonce_marker(CANARY_TMUX),
            SpawnNonceMarker::Known(fixture.context.execution_nonce.clone())
        );
        let rollout_marker = crate::services::tmux_common::session_temp_path(
            CANARY_TMUX,
            crate::services::tmux_common::CODEX_TUI_ROLLOUT_MARKER_TEMP_EXT,
        );
        let owned: serde_json::Value =
            serde_json::from_slice(&fs::read(rollout_marker).unwrap()).unwrap();
        assert_eq!(
            owned["codex_ownership"]["execution_nonce"],
            fixture.context.execution_nonce
        );
    }
    if matches!(marker, HistoricalMarker::OwnedBoot) {
        assert!(dedupe::evict_dead_tmux_mirror(CANARY_TMUX));
        assert!(dedupe::runtime_binding_for_tmux_session(CANARY_TMUX).is_none());
    }
    let channel = serenity::ChannelId::new(CANARY_CHANNEL);
    let identity = restore_disk_head(&mut fixture).await;
    let initial = fixture.shared.mailbox(channel).snapshot().await;
    let prompt = initial.intervention_queue[0].text.clone();
    assert!(
        crate::services::discord::inflight::load_inflight_state_read_only_result(
            &ProviderKind::Codex,
            CANARY_CHANNEL,
        )
        .unwrap()
        .is_none()
    );
    assert!(!dedupe::clear_relaunch::relaunch_open(CANARY_TMUX));
    let activity = settled_owner_observation(
        "B1_AFTER_ABSENCE superseded_retries",
        || activity::activity_now(&fixture.shared, &ProviderKind::Codex, channel),
        |sample| sample.reason == "superseded",
    )
    .await;
    assert_eq!(
        (activity.activity, activity.reason),
        (Activity::Idle, "no_session")
    );
    if matches!(
        marker,
        HistoricalMarker::ForeignIdentity
            | HistoricalMarker::RenamedIdentity
            | HistoricalMarker::MissingIdentity
    ) {
        let pool = fixture.shared.pg_pool.as_ref().unwrap();
        sqlx::query("UPDATE sessions SET identity_kind = NULL, discord_token_hash = NULL")
            .execute(pool)
            .await
            .unwrap();
        // The identity holder sits on another host, or on this host under the pre-rename tmux name.
        let holder = match marker {
            HistoricalMarker::ForeignIdentity => Some(format!(
                "codex/{}/old-mac-mini:{CANARY_TMUX}",
                fixture.shared.token_hash
            )),
            HistoricalMarker::RenamedIdentity => Some(
                crate::services::discord::adk_session::build_namespaced_session_key(
                    &fixture.shared.token_hash,
                    &ProviderKind::Codex,
                    "AgentDesk-codex-adk-codex-tui-e2e-renamed",
                ),
            ),
            _ => None,
        };
        if let Some(holder) = holder {
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, status, channel_id,
                                       identity_kind, discord_token_hash, last_heartbeat)
                 VALUES ($1, 'codex', 'disconnected', $2, 'discord_channel', $3,
                         NOW() - INTERVAL '60 days')",
            )
            .bind(holder)
            .bind(CANARY_CHANNEL.to_string())
            .bind(&fixture.shared.token_hash)
            .execute(pool)
            .await
            .unwrap();
        }
    }
    let unowned_row: Option<(i64, String)> = if matches!(marker, HistoricalMarker::MissingIdentity)
    {
        assert!(crate::services::tui_o::turn_mode::transcript_turns(
            CANARY_CHANNEL
        ));
        assert!(!dedupe::clear_relaunch::relaunch_open(CANARY_TMUX));
        Some(
            sqlx::query_as(
                "SELECT id, session_key FROM sessions WHERE provider = 'codex'
             AND channel_id = $1 AND identity_kind IS NULL AND discord_token_hash IS NULL",
            )
            .bind(CANARY_CHANNEL.to_string())
            .fetch_one(fixture.shared.pg_pool.as_ref().unwrap())
            .await
            .unwrap(),
        )
    } else {
        None
    };
    if !matches!(
        marker,
        HistoricalMarker::ForeignIdentity
            | HistoricalMarker::RenamedIdentity
            | HistoricalMarker::MissingIdentity
    ) {
        let blocked = crate::services::discord::router::hosted_tui_promote_readiness_blocked(
            &fixture.shared,
            &ProviderKind::Codex,
            channel,
        )
        .await;
        assert!(
            !blocked,
            "{marker:?}: confirmed absence must pass real readiness without clear; head={identity:?}"
        );
    }
    let (hold_tx, hold_rx) = mpsc::channel();
    *crate::services::codex_tui::verified_hold::HOLD_ENTERED_FOR_TESTS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = Some(hold_tx);
    let _hold_reset = HoldHookReset;
    fixture.fake.take_calls();
    let deps = crate::services::discord::router::IntakeDeps {
        http: &api.http,
        cache: None,
        ctx_for_chained_dispatch: None,
        shared: &fixture.shared,
        token: TEST_BOT,
    };
    let outcome = crate::services::discord::queue_dispatch::kickoff::kickoff_idle_queue_channel(
        &deps,
        &ProviderKind::Codex,
        channel,
    )
    .await;
    assert!(
        outcome.started,
        "{marker:?}: restored head never entered real intake"
    );
    let guard = fixture.turn_failure_guard().await;
    let held = async {
        loop {
            match hold_rx.try_recv() {
                Ok(tmux) => break tmux,
                Err(mpsc::TryRecvError::Empty) => {
                    tokio::time::sleep(Duration::from_millis(10)).await
                }
                Err(mpsc::TryRecvError::Disconnected) => std::future::pending().await,
            }
        }
    };
    let new = tokio::select! {
        new = fixture.wait_new_context() => {
            assert_ne!(new.execution_nonce, fixture.context.execution_nonce);
            assert!(!dedupe::codex_verified_o_source_allowed(CANARY_CHANNEL, &fixture.old_source));
            Some(fixture.publish_context(new, &api, false, &mut Vec::new()).await)
        }
        held_tmux = held => {
            assert_eq!(held_tmux, CANARY_TMUX);
            eprintln!("B1_PROVIDER_HOLD_ENTERED marker={marker:?} head={identity:?}");
            guard.token.cancelled.store(true, Ordering::SeqCst);
            None
        }
        _ = async {
            while fixture.shared.mailbox(channel).snapshot().await.cancel_token.is_some() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        } => None,
    };
    tokio::time::timeout(Duration::from_secs(15), async {
        while fixture
            .shared
            .mailbox(channel)
            .snapshot()
            .await
            .cancel_token
            .is_some()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the controlled provider must release its mailbox before assertions");
    let calls = fixture.fake.take_calls();
    let launches = calls
        .iter()
        .filter(|call| call.starts_with("new-session "))
        .count();
    assert_eq!(
        launches, 1,
        "{marker:?}: real provider must cold-launch the restored head once; actual calls={calls:?}"
    );
    let new = new.expect("a provider hold is not a fresh launch");
    assert!(
        matches!(hold_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "a successful fresh submission must never enter preserving hold"
    );
    assert_eq!(
        request_rx
            .try_recv()
            .expect("actual provider entry observed"),
        stale.then(|| NATIVE_ID.to_owned()),
        "the warm/stale matrix must reach the driver with its requested selector"
    );
    assert_eq!(new.launch_mode, "fresh");
    assert_eq!(new.source_policy.as_deref(), Some("verified"));
    assert!(new.expected_native_session_id.is_none());
    let argv: Vec<String> =
        serde_json::from_slice(&fs::read(fixture.root.path().join("fresh-argv.json")).unwrap())
            .unwrap();
    assert!(!argv.iter().any(|arg| arg == "resume" || arg == NATIVE_ID));
    assert!(
        argv.iter().any(|arg| arg.contains(&prompt)),
        "the fresh CLI must receive the restored text: {argv:?}"
    );
    assert!(
        !calls.iter().any(|call| call.starts_with("kill-session")),
        "{calls:?}"
    );
    assert_eq!(fs::read(old_rollout).unwrap(), old_body);
    assert_eq!(fs::read(old_archive).unwrap(), old_archive_bytes);
    assert!(
        fs::read(fixture.history())
            .unwrap()
            .starts_with(&old_history)
    );
    assert_eq!(
        dedupe::binding_context::execution_context("codex", &fixture.context.execution_nonce)
            .unwrap(),
        fixture.context
    );
    assert!(!dedupe::clear_relaunch::relaunch_open(CANARY_TMUX));
    let after = fixture.shared.mailbox(channel).snapshot().await;
    assert!(after.intervention_queue.is_empty() && after.pending_user_dispatch.is_none());
    if let Some(expected_row) = unowned_row {
        let pool = fixture.shared.pg_pool.as_ref().unwrap();
        let channel_text = CANARY_CHANNEL.to_string();
        let canonical = CanonicalSessionIdentity {
            kind: SessionIdentityKind::DiscordChannel,
            discord_token_hash: &fixture.shared.token_hash,
            channel_id: &channel_text,
        };
        for key in [Some(expected_row.1.as_str()), None] {
            let resolved =
                crate::db::dispatched_session_canonical_identity::resolve_session_row_pg(
                    pool,
                    key,
                    Some("codex"),
                    Some(canonical),
                )
                .await
                .unwrap();
            assert_eq!(resolved.as_ref(), Some(&expected_row));
        }
        let identity: (String, String) =
            sqlx::query_as("SELECT identity_kind, discord_token_hash FROM sessions WHERE id = $1")
                .bind(expected_row.0)
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(identity.0, "discord_channel");
        assert_eq!(identity.1, fixture.shared.token_hash);
        assert_eq!(
            crate::services::discord::host_key_derivation::derive_channel_session_name(
                pool,
                std::slice::from_ref(&fixture.shared.token_hash),
                &ProviderKind::Codex,
                CANARY_CHANNEL,
            )
            .await
            .unwrap(),
            CANARY_TMUX
        );
        assert!(
            !crate::services::discord::host_defer_gate::nameless_channel_deferred(
                &fixture.shared,
                &ProviderKind::Codex,
                CANARY_CHANNEL,
            )
            .await
        );
    }
    let (disk, _) =
        crate::services::turn_orchestrator::test_support::load_channel_pending_queue_checked(
            &ProviderKind::Codex,
            &fixture.shared.token_hash,
            channel,
        )
        .unwrap();
    assert!(disk.is_empty());
    let sent = tokio::time::timeout(Duration::from_secs(15), async {
        let mut sent = Vec::new();
        loop {
            sent.extend(api.take());
            let completed = sent.iter().any(|call| {
                let mut parts = call.splitn(3, ' ');
                let method = parts.next().unwrap_or_default();
                let path = parts.next().unwrap_or_default();
                let body = parts.next().unwrap_or_default();
                matches!(method, "POST" | "PATCH")
                    && path.contains(&format!("/channels/{CANARY_CHANNEL}/messages"))
                    && serde_json::from_str::<serde_json::Value>(body).is_ok_and(|value| {
                        value["content"].as_str().is_some_and(|content| {
                            crate::services::discord::session_banner::relays_body(
                                content,
                                "clear relaunch completed",
                            )
                        })
                    })
            });
            let summary = sent.iter().any(|call| {
                let mut parts = call.splitn(3, ' ');
                let method = parts.next().unwrap_or_default();
                let path = parts.next().unwrap_or_default();
                let body = parts.next().unwrap_or_default();
                method == "POST"
                    && path.contains(&format!("/channels/{CANARY_CHANNEL}/messages"))
                    && serde_json::from_str::<serde_json::Value>(body).is_ok_and(|value| {
                        value["content"]
                            .as_str()
                            .is_some_and(|content| content.starts_with("-# ⏱️ "))
                    })
            });
            if completed && summary {
                break sent;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the completed bridge must publish its final response");
    assert_one_completed_response(&sent);
    guard.finish();
}

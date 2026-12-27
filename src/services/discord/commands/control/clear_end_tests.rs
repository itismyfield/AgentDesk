#![cfg(unix)]

use std::sync::Arc;
use std::sync::atomic::Ordering;

use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId, UserId};

use super::super::SESSION_CLEARED_RESPONSE;
use super::clear_channel_session_state;
use super::clear_persist_failure_tests::{boundary_rows, queue_len, seed_backlog, session_state};
use crate::services::discord::host_defer_gate::tests::{map_channel, postgres};
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use crate::services::discord::{SharedData, make_shared_data_for_tests_with_storage};
use crate::services::provider::cancel_token_cleanup::executor::{
    TmuxCleanupIntent, take_requested_intents_for_test,
};
use crate::services::provider::{CancelToken, ProviderKind};

const OLD_SESSION: &str = "provider-session-before-clear";
const END_UNCONFIRMED: &str = "이전 세션 프로세스의 종료를 확인하지 못했어요.";

async fn clear(shared: &Arc<SharedData>, provider: &ProviderKind, channel: ChannelId) -> String {
    let http = Arc::new(serenity::Http::new(""));

    let clear = clear_channel_session_state(&http, shared, provider, channel, "/clear");
    clear.await.expect("a clear always commits").reply()
}

async fn stored_selectors(pool: &sqlx::PgPool, key: &str) -> (Option<String>, Option<String>) {
    let query =
        "SELECT claude_session_id, raw_provider_session_id FROM sessions WHERE session_key = $1";
    sqlx::query_as(query)
        .bind(key)
        .fetch_one(pool)
        .await
        .expect("read both selectors from the session row")
}

async fn occupy_session(pool: &sqlx::PgPool, key: &str, nonce: &str) {
    sqlx::query(
        "UPDATE sessions SET status = 'turn_active', active_turn_nonce = $2 WHERE session_key = $1",
    )
    .bind(key)
    .bind(nonce)
    .execute(pool)
    .await
    .unwrap();
}

async fn occupancy(pool: &sqlx::PgPool, key: &str) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, active_turn_nonce FROM sessions WHERE session_key = $1")
        .bind(key)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn require_atomic_close(pool: &sqlx::PgPool) {
    sqlx::query(
        "ALTER TABLE sessions ADD CONSTRAINT fixture_atomic_close CHECK (
        claude_session_id IS NOT NULL OR status <> 'turn_active'
    )",
    )
    .execute(pool)
    .await
    .unwrap();
}

struct Managed {
    tmux: String,
    key: String,
}

impl Managed {
    async fn start(
        shared: &Arc<SharedData>,
        pool: &sqlx::PgPool,
        provider: &ProviderKind,
        (channel, name): (ChannelId, &str),
    ) -> Self {
        let managed = Self::launch(shared, provider, (channel, name)).await;
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, claude_session_id)
             VALUES ($1, $2, 'idle', $3)",
        )
        .bind(&managed.key)
        .bind(provider.as_str())
        .bind(OLD_SESSION)
        .execute(pool)
        .await
        .expect("stored provider session");
        managed
    }

    async fn launch(
        shared: &Arc<SharedData>,
        provider: &ProviderKind,
        (channel, name): (ChannelId, &str),
    ) -> Self {
        let tmux = provider.build_tmux_session_name(name);
        map_channel(shared, channel, name).await;
        let mut data = shared.core.lock().await;
        data.sessions.get_mut(&channel).unwrap().session_id = Some(OLD_SESSION.into());
        drop(data);
        let key = super::super::super::adk_session::build_adk_session_key;
        let key = key(shared, channel, provider, None)
            .await
            .expect("session key");
        Self { tmux, key }
    }
}

#[tokio::test]
async fn provider_reset_archives_subagent_threads_only_when_the_session_is_replaced_pg() {
    use super::{ManagedReset, reset_channel_provider_state, reset_provider_session_if_pending};
    use crate::services::discord::commands::ProviderSettingsExt;
    use crate::services::discord::settings::load_bot_settings;
    use crate::services::discord::test_fixtures::archive_tests::ArchiveMock;
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let _hosts = crate::config::session_hosts::force_for_test(None, &[]);
    let (db, pool) = postgres().await;
    for (i, (provider, other)) in [
        (ProviderKind::Claude, ProviderKind::Codex),
        (ProviderKind::Codex, ProviderKind::Claude),
    ]
    .into_iter()
    .enumerate()
    {
        let shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let token = "test-token";
        shared.http.cached_bot_token.set(token.to_owned()).unwrap();
        let channel = ChannelId::new(871_600 + i as u64);
        let parent = ChannelId::new(871_700 + i as u64);
        let name = format!("reset-once-{i}");
        let managed = Managed::start(&shared, &pool, &provider, (channel, &name)).await;
        let archive = ArchiveMock::start(channel.get()).await;
        let http = &archive.discord.http;
        let other_key = format!("{}:{channel}", other.as_str());
        let own_key = format!("{}:{channel}", provider.as_str().to_uppercase());
        let parent_key = format!("{}:{parent}", provider.as_str());
        let mut saved = crate::services::discord::DiscordBotSettings::default();
        saved.channel_fast_modes.insert(parent.to_string(), true);
        saved.channel_fast_modes.insert(channel.to_string(), false);
        saved.channel_fast_mode_reset_pending.extend([
            own_key,
            channel.to_string(),
            other_key.clone(),
            parent_key.clone(),
        ]);
        saved.try_save_bot_settings(token).unwrap();
        *shared.settings.write().await = load_bot_settings(token);
        let feature = shared
            .feature_settings_channel_id(channel, Some(parent))
            .await;
        assert_eq!(feature, channel);
        let preserved =
            reset_channel_provider_state(http, &shared, &provider, channel, false, None).await;
        assert!(matches!(preserved, ManagedReset::Applied(_)));
        assert_eq!(
            stored_selectors(&pool, &managed.key).await.0.as_deref(),
            Some(OLD_SESSION)
        );
        archive.no_new_archive(0).await;
        sqlx::query("ALTER TABLE sessions ADD CONSTRAINT fixture_no_reset CHECK (claude_session_id IS NOT NULL) NOT VALID")
            .execute(&pool).await.unwrap();
        let reset =
            reset_provider_session_if_pending(http, &shared, &provider, channel, feature, None)
                .await;
        assert!(matches!(reset, Some(ManagedReset::Refused(_))));
        assert_eq!(
            load_bot_settings(token)
                .channel_fast_mode_reset_pending
                .len(),
            4
        );
        assert_eq!(
            stored_selectors(&pool, &managed.key).await.0.as_deref(),
            Some(OLD_SESSION)
        );
        assert_eq!(
            shared.core.lock().await.sessions[&channel]
                .session_id
                .as_deref(),
            Some(OLD_SESSION)
        );
        archive.no_new_archive(0).await;
        sqlx::query("ALTER TABLE sessions DROP CONSTRAINT fixture_no_reset")
            .execute(&pool)
            .await
            .unwrap();
        let reset =
            reset_provider_session_if_pending(http, &shared, &provider, channel, feature, None)
                .await;
        assert!(matches!(reset, Some(ManagedReset::Applied(_))));
        let remaining: std::collections::HashSet<_> = [other_key, parent_key].into_iter().collect();
        assert_eq!(
            load_bot_settings(token).channel_fast_mode_reset_pending,
            remaining
        );
        assert_eq!(
            shared.settings.read().await.channel_fast_mode_reset_pending,
            remaining
        );
        assert_eq!(stored_selectors(&pool, &managed.key).await, (None, None));
        assert_eq!(
            reset_provider_session_if_pending(http, &shared, &provider, channel, feature, None)
                .await,
            None
        );
        if provider == ProviderKind::Claude {
            archive.archived_once().await;
        }
        let repeated =
            reset_channel_provider_state(http, &shared, &provider, channel, true, None).await;
        assert!(matches!(repeated, ManagedReset::Applied(_)));
        archive
            .no_new_archive(if provider == ProviderKind::Claude {
                1
            } else {
                0
            })
            .await;
        shared
            .settings
            .write()
            .await
            .channel_fast_modes
            .remove(&channel.to_string());
        assert_eq!(
            shared
                .feature_settings_channel_id(channel, Some(parent))
                .await,
            parent
        );
        let _parent_transition = shared
            .session_transition_locks
            .acquire(parent)
            .await
            .unwrap();
        let reset =
            reset_provider_session_if_pending(http, &shared, &provider, channel, parent, None)
                .await;
        assert!(matches!(reset, Some(ManagedReset::Refused(_))));
        assert_eq!(
            load_bot_settings(token).channel_fast_mode_reset_pending,
            remaining
        );
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn reset_preserves_session_link_without_confirmed_execution_end_pg() {
    use super::{ManagedReset, reset_channel_provider_state};

    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool) = postgres().await;
    require_atomic_close(&pool).await;
    let shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let mock = crate::services::discord::test_fixtures::discord_http::MockDiscord::start().await;
    let http = mock.http.clone();
    let provider = ProviderKind::Claude;
    for (i, case) in ["successor", "unknown", "leased"].into_iter().enumerate() {
        let channel = ChannelId::new(1_479_671_304_930_000_000 + i as u64);
        let name = format!("adk-reset-k06-{i}-{}", uuid::Uuid::new_v4().simple());
        let managed = Managed::start(&shared, &pool, &provider, (channel, &name)).await;
        let active = matches!(case, "successor" | "unknown").then(|| Arc::new(CancelToken::new()));
        if let Some(token) = &active {
            assert!(
                crate::services::discord::mailbox_try_start_turn(
                    &shared,
                    channel,
                    token.clone(),
                    UserId::new(1),
                    MessageId::new(channel.get() + 10)
                )
                .await
            );
        }
        let nonce = match case {
            "successor" | "unknown" => active.as_ref().unwrap().turn_nonce().unwrap(),
            _ => "own-turn",
        };
        occupy_session(&pool, &managed.key, nonce).await;
        let guard = if matches!(case, "successor" | "leased") {
            Some(
                shared
                    .session_transition_locks
                    .acquire(channel)
                    .await
                    .unwrap(),
            )
        } else {
            None
        };
        let cancelled = Arc::new(CancelToken::new());
        cancelled.cancelled.store(true, Ordering::SeqCst);
        let start = match case {
            "successor" => Some((guard.as_ref().unwrap(), Some(&cancelled))),
            _ => None,
        };

        let reset =
            reset_channel_provider_state(&http, &shared, &provider, channel, true, start).await;
        let recorded = occupancy(&pool, &managed.key).await;
        let selectors = stored_selectors(&pool, &managed.key).await;
        assert!(matches!(reset, ManagedReset::Refused(_)), "{case}");
        assert!(take_requested_intents_for_test().is_empty(), "{case}");
        assert_eq!(
            session_state(&shared, channel).await.0.as_deref(),
            Some(OLD_SESSION),
            "{case}"
        );
        assert_eq!(
            recorded,
            ("turn_active".into(), Some(nonce.into())),
            "{case}"
        );
        assert_eq!(selectors.0.as_deref(), Some(OLD_SESSION), "{case}");
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn non_tmux_clear_closes_the_stopped_session_and_resets_tokens_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool) = postgres().await;
    require_atomic_close(&pool).await;
    let shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let provider = ProviderKind::Antigravity;
    let channel = ChannelId::new(1_479_671_304_930_000_009);
    let managed = Managed::start(&shared, &pool, &provider, (channel, "adk-k06-gy-clear")).await;
    let token = Arc::new(CancelToken::new());
    occupy_session(&pool, &managed.key, "prior-turn").await;
    sqlx::query(
        "UPDATE sessions SET raw_provider_session_id = $2, tokens = 45 WHERE session_key = $1",
    )
    .bind(&managed.key)
    .bind(OLD_SESSION)
    .execute(&pool)
    .await
    .unwrap();
    assert!(
        crate::services::discord::mailbox_try_start_turn(
            &shared,
            channel,
            token.clone(),
            UserId::new(1),
            MessageId::new(channel.get() + 10),
        )
        .await
    );

    clear(&shared, &provider, channel).await;
    assert!(token.cancelled.load(Ordering::SeqCst));
    assert_eq!(
        take_requested_intents_for_test(),
        [TmuxCleanupIntent::PreserveSession]
    );
    assert_eq!(occupancy(&pool, &managed.key).await.0, "disconnected");
    assert_eq!(stored_selectors(&pool, &managed.key).await, (None, None));
    let tokens: i64 = sqlx::query_scalar("SELECT tokens FROM sessions WHERE session_key = $1")
        .bind(&managed.key)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(tokens, 0);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn clearing_a_nonhosted_selector_without_end_authority_preserves_occupancy_pg() {
    use crate::services::discord::adk_session::finish_provider_reset;

    let (db, pool) = postgres().await;
    let shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let key = "k06-selector-with-new-turn";
    sqlx::query("INSERT INTO sessions (session_key, claude_session_id, raw_provider_session_id) VALUES ($1, $2, $2)")
        .bind(key).bind(OLD_SESSION).execute(&pool).await.unwrap();
    occupy_session(&pool, key, "different-turn").await;

    assert_eq!(
        finish_provider_reset(shared.pg_pool.as_ref(), key, false)
            .await
            .unwrap()
            .as_deref(),
        Some(OLD_SESSION)
    );
    assert_eq!(stored_selectors(&pool, key).await, (None, None));
    assert_eq!(
        occupancy(&pool, key).await,
        ("turn_active".into(), Some("different-turn".into()))
    );
    assert!(
        finish_provider_reset(shared.pg_pool.as_ref(), "missing-row", true,)
            .await
            .unwrap()
            .is_none()
    );
    pool.close().await;
    db.drop().await;
}

const HOSTED_NEVER_ATTACHED_CHANNEL: u64 = 1_479_671_305_092_000_000;

#[test]
fn a_hosted_clear_ends_a_never_attached_pending_with_recorded_evidence_pg() {
    use crate::services::discord::krx_session_host_test_host::hosted_termination_rig as hosted;
    let path = concat!(
        module_path!(),
        "::a_hosted_clear_ends_a_never_attached_pending_with_recorded_evidence_pg"
    );
    if !hosted::in_child(path, HOSTED_NEVER_ATTACHED_CHANNEL) {
        return;
    }
    let rig = hosted::P11TerminationRig::boot(HOSTED_NEVER_ATTACHED_CHANNEL);
    let install = rig.thread_installer();
    install();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .on_thread_start(install)
        .build()
        .unwrap();
    runtime.block_on(async {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let (db, pool) = postgres().await;
        let shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let channel = ChannelId::new(HOSTED_NEVER_ATTACHED_CHANNEL);
        let provider = ProviderKind::Claude;
        map_channel(&shared, channel, "p11-clear").await;
        let key = super::super::super::adk_session::build_adk_session_key;
        let key = key(&shared, channel, &provider, None)
            .await
            .expect("session key");
        let switches = rig
            .bind_never_attached(&pool, &shared.token_hash, &key)
            .await;
        let pending = (hosted::HostedState::Pending, hosted::EXECUTION.to_string());

        switches.set_terminate(Some(false));
        seed_backlog(&shared, &provider, channel).await;
        let reply = clear(&shared, &provider, channel).await;
        assert!(reply.contains(END_UNCONFIRMED), "{reply}");
        assert!(rig.writes().is_empty(), "no pane is closed");
        assert_eq!(hosted::row(&pool, &key).await, Some(pending));
        assert_eq!(
            queue_len(&shared, channel).await,
            0,
            "the clear drops the queue"
        );

        switches.set_terminate(Some(true));
        let reply = clear(&shared, &provider, channel).await;
        assert_eq!(reply, SESSION_CLEARED_RESPONSE);
        assert_eq!(rig.writes().len(), 1, "one close reaches the pane");
        let retired = (hosted::HostedState::Retired, hosted::EXECUTION.to_string());
        assert_eq!(hosted::row(&pool, &key).await, Some(retired));
        pool.close().await;
        db.drop().await;
    });
}

#[tokio::test]
async fn a_held_hosted_threads_clear_ends_its_stored_row_not_a_guessed_tmux_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
    use crate::db::session_transcripts::{
        PersistSessionTranscript, fetch_recent_channel_prompt_context, persist_turn_db,
    };
    use crate::services::session_host::session_fixture_tests::SessionFixture;
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool) = postgres().await;
    let shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let (provider, parent) = (ProviderKind::Claude, 1_479_671_304_900_000_030);
    let hosted = SessionFixture::start();
    let _hosts = crate::config::session_hosts::force_at_for_test(
        Some("test-node"),
        &[(parent, "test-node")],
        hosted.socket(),
        None,
    );
    for n in [1, 2, 3] {
        let thread = ChannelId::new(parent + n);
        let _thread = force_relation_for_test(thread.get(), Relation::Child { parent });
        let name = format!("adk-clear-held-{n}-{}", uuid::Uuid::new_v4().simple());
        let managed = Managed::launch(&shared, &provider, (thread, &name)).await;
        let mut owner = test_support::owner(&thread.get().to_string());
        (owner.discord_token_hash, owner.logical_key) =
            (shared.token_hash.clone(), managed.tmux.clone());
        owner.runtime_root = crate::config::runtime_root().unwrap().display().to_string();
        let raw = match n {
            1 => Some(test_support::wire(&test_support::record(
                &owner,
                "nonce-held",
                HostedState::Pending,
            ))),
            2 => Some(serde_json::json!({"schema": 99})),
            _ => None,
        };
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash,
                                   channel_id, claude_session_id, hosted_execution)
             VALUES ($1, 'claude', 'idle', 'discord_channel', $2, $3, $4, $5)",
        )
        .bind(&managed.key)
        .bind(&shared.token_hash)
        .bind(thread.get().to_string())
        .bind(OLD_SESSION)
        .bind(raw)
        .execute(&pool)
        .await
        .expect("seed the thread's row");
        for (channel, message) in [(parent, "parent input"), (thread.get(), "thread input")] {
            assert!(
                persist_turn_db(
                    Some(&pool),
                    PersistSessionTranscript {
                        turn_id: &format!("thread-clear-{n}-{channel}"),
                        session_key: None,
                        channel_id: Some(&channel.to_string()),
                        agent_id: None,
                        provider: Some(provider.as_str()),
                        user_message: message,
                        assistant_message: "answer",
                        events: &[],
                        duration_ms: None,
                        turn_started_at_millis: None,
                    },
                )
                .await
                .unwrap()
            );
        }

        let reply = clear(&shared, &provider, thread).await;

        if n == 3 {
            assert_eq!(reply, SESSION_CLEARED_RESPONSE);
            assert_eq!(stored_selectors(&pool, &managed.key).await, (None, None));
        } else {
            assert!(reply.contains(END_UNCONFIRMED), "{n}: {reply}");
        }
        assert!(take_requested_intents_for_test().is_empty(), "{n}");
        assert!(
            !hosted
                .core
                .world()
                .calls
                .iter()
                .any(|call| call == "terminal.kill"),
            "{n}: no guessed end"
        );
        let fenced: bool = sqlx::query_scalar(
            "SELECT provider_resume_fence IS NOT NULL FROM sessions WHERE session_key = $1",
        )
        .bind(&managed.key)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(fenced, "{n}: the cleared conversation is not resumed");
        let (pairs, boundary) =
            fetch_recent_channel_prompt_context(&pool, &thread.get().to_string(), 3)
                .await
                .unwrap();
        assert_eq!(
            boundary.unwrap().previous_session.unwrap().session_id,
            OLD_SESSION
        );
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].user_message, "thread input");
        let (parent_pairs, parent_boundary) =
            fetch_recent_channel_prompt_context(&pool, &parent.to_string(), 3)
                .await
                .unwrap();
        assert!(parent_boundary.is_none());
        assert!(
            parent_pairs
                .iter()
                .all(|pair| pair.user_message == "parent input")
        );
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn previous_session_rejects_a_foreign_owner_and_omits_an_untrusted_path_pg() {
    use crate::services::claude_tui::transcript_tail::claude_transcript_path;
    use crate::services::discord::previous_provider_session::{Selection, for_channel};
    use crate::services::tmux_common::write_claude_session_auth;

    let host = crate::config::pin_runtime_host_for_test();
    let (db, pool) = postgres().await;
    let shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let channel = ChannelId::new(1_479_671_305_009_000_000);
    let provider = ProviderKind::Claude;
    let cwd = host.root.path();
    let id = uuid::Uuid::new_v4().to_string();
    let logical = format!("adk-owner-{id}");
    let transcript =
        |id: &str| claude_transcript_path(cwd, id, Some(host.claude_home.path())).unwrap();
    let file = transcript(&id);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "{}\n").unwrap();
    let selected = Selection {
        session_id: Some(&id),
        cwd: Some(cwd),
        logical: Some(&logical),
        key: None,
    };
    let captured = for_channel(&shared, &provider, channel, selected)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(captured.path, Some(file.canonicalize().unwrap()));
    let foreign = crate::services::discord::adk_session::build_namespaced_session_key(
        "other-bot",
        &provider,
        &logical,
    );
    let wrong = Selection {
        key: Some(&foreign),
        ..selected
    };
    assert!(
        for_channel(&shared, &provider, channel, wrong)
            .await
            .is_err()
    );
    let linked = uuid::Uuid::new_v4().to_string();
    std::os::unix::fs::symlink(&file, transcript(&linked)).unwrap();
    let link = Selection {
        session_id: Some(&linked),
        ..selected
    };
    let untrusted = for_channel(&shared, &provider, channel, link)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((untrusted.session_id, untrusted.path), (linked, None));
    write_claude_session_auth(&logical, &id, "different-profile").unwrap();
    let foreign = for_channel(&shared, &provider, channel, selected)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((foreign.session_id, foreign.path), (id, None));
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn a_clear_leaves_an_adopted_thread_this_process_has_not_restored_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
    const SID: &str = "82650000-0000-4000-8000-000000000091";
    let _root = crate::config::TestRuntimeRootGuard::new();
    let transcript = crate::config::runtime_root()
        .unwrap()
        .join(format!("{SID}.jsonl"));
    std::fs::write(&transcript, "{}\n").unwrap();
    let (db, pool) = postgres().await;
    let shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(826_591);
    map_channel(&shared, channel, "adopted").await;
    let owner = test_support::owner(&channel.to_string());
    let managed = test_support::record(&owner, "adopted-nonce", HostedState::Bound);
    let record = test_support::externally_owned(&managed, &transcript, SID);
    test_support::insert_session(&pool, &record).await;
    seed_backlog(&shared, &provider, channel).await;

    let mut sessions_lock = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE sessions IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *sessions_lock)
        .await
        .unwrap();
    let http = Arc::new(serenity::Http::new(""));
    let cleared = {
        let clear = clear_channel_session_state(&http, &shared, &provider, channel, "/clear");
        tokio::pin!(clear);
        let held = tokio::time::timeout(std::time::Duration::from_millis(1_200), &mut clear).await;
        sessions_lock.rollback().await.unwrap();
        match held {
            Ok(result) => result,
            Err(_) => clear.await,
        }
    };

    assert_eq!(queue_len(&shared, channel).await, 1, "waiting input stays");
    assert!(boundary_rows(&pool, channel).await.is_empty());
    assert!(cleared.is_err());
    drop(shared);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn a_thread_configured_after_adoption_keeps_its_input_when_pg_is_down_pg() {
    assert_adopted_input_survives_pg_outage(Some(826_500)).await;
}

#[tokio::test]
async fn a_thread_without_parent_keeps_its_input_when_pg_is_down_pg() {
    assert_adopted_input_survives_pg_outage(None).await;
}

async fn assert_adopted_input_survives_pg_outage(parent: Option<u64>) {
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
    use crate::services::discord::external_adopt::external_refusal;
    const SID: &str = "82650000-0000-4000-8000-000000000092";
    let _root = crate::config::TestRuntimeRootGuard::new();
    let root = crate::config::runtime_root().unwrap();
    let transcript = root.join(format!("{SID}.jsonl"));
    std::fs::write(&transcript, "{}\n").unwrap();
    let (db, pool) = postgres().await;
    let shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(826_592);
    map_channel(&shared, channel, "configured-later").await;
    let owner = test_support::owner(&channel.to_string());
    let managed = test_support::record(&owner, "configured-later-nonce", HostedState::Bound);
    let record = test_support::externally_owned(&managed, &transcript, SID);
    test_support::insert_session(&pool, &record).await;
    seed_backlog(&shared, &provider, channel).await;
    if parent.is_some() {
        let org = crate::runtime_layout::org_schema_path(&root);
        std::fs::create_dir_all(org.parent().unwrap()).unwrap();
        std::fs::write(
            org,
            format!(
                "version: 1\nagents: {{ag: {{display_name: ag, provider: claude}}}}\nchannels: {{by_id: {{'{channel}': {{agent: ag}}}}}}\n"
            ),
        )
        .unwrap();
    }
    pool.close().await;

    let http = Arc::new(serenity::Http::new(""));
    let mock = discord_mock::DiscordMockState::new();
    mock.add_thread_kind(channel.get(), parent, 11);
    let (proxy, _, server) = discord_mock::start(mock).await;
    let thread_read = serenity::HttpBuilder::new("test-token")
        .proxy(proxy)
        .ratelimiter_disabled(true)
        .build();
    for discord in [None, Some(Arc::new(thread_read))] {
        let _rest = discord.map(crate::services::discord::rest_for_test);
        let refusal = external_refusal(&shared, channel).await;
        let cleared =
            clear_channel_session_state(&http, &shared, &provider, channel, "/clear").await;
        assert_eq!(queue_len(&shared, channel).await, 1, "waiting input stays");
        assert!(refusal.is_some());
        assert!(cleared.is_err());
    }
    server.abort();
    drop(shared);
    db.drop().await;
}

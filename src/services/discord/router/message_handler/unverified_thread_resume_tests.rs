//! The session a thread turn selects, read where the intake prepares it.

use super::REASON;
use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
use crate::services::claude::{fresh_notice, tui_session_launch::ResumePane};
use crate::services::discord::prompt_builder::{DispatchProfile, load_channel_recent_context};
use crate::services::discord::router::message_handler::intake_turn::session_preparation as prep;
use crate::services::platform::tmux::PaneLiveness::{self, DeadOrAbsent, Live, ProbeError};
use crate::services::provider::ProviderKind::{self, Claude, Codex};
use crate::services::session_host::surface_policy::VerifiedSurface;
use crate::services::tmux_diagnostics::PaneLivenessOverrideGuard as Pane;
use crate::services::tui_o::channel_policy::{Adoption, BootChannels};
use crate::services::tui_o::cutover::{claude_thread, test_override};
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_prompt_dedupe::binding_events as p5;
use poise::serenity_prelude::ChannelId;
use serde_json::json;

const NATIVE: &str = "8372aaaa-0000-4000-8000-000000000001";
const TMUX: &str = "AgentDesk-claude-routine-process-8372";
const PARENT: u64 = 8_372_100;

/// `thread` as boot leaves a thread found under a late-adopt Claude TUI `parent`.
pub(in crate::services::discord) fn thread_child(
    thread: u64,
    parent: u64,
) -> test_override::ChannelsGuard {
    let channels = json!({"claude": {"id": parent.to_string(), "runtime": "tui"}});
    let writer = json!({"channels": [parent], "late_adopt": true});
    let config: crate::config::Config = serde_json::from_value(json!({
        "server": {}, "agents": [{"id": "c", "name": "C", "channels": channels}],
        "tui_o": {"writer": writer, "turn": {"channels": [parent]}}
    }))
    .unwrap();
    let pending = |_: &_, _| {
        Ok(std::collections::BTreeMap::from([(
            parent,
            Adoption::Pending,
        )]))
    };
    let boot = BootChannels::validate(&config).unwrap();
    let boot = boot.seeded_for_test(&config, pending).unwrap();
    let ids = (thread.to_string(), parent.to_string());
    let surface = json!({"id": ids.0, "parent_id": ids.1, "type": 11, "name": "t"});
    let surface = serde_json::from_value(surface).unwrap();
    boot.reserve_boot_children(&[(thread, parent)]);
    let surface = VerifiedSurface::from_discord_for_test(&surface, ClaudeTui).unwrap();
    assert!(boot.resolve_child_for_test(thread, surface, false));
    test_override::force_boot(boot)
}

/// One way a turn differs from a person's reply to a routine's process session on a gone pane.
enum Turn {
    Reply,
    By(ProviderKind),
    Pane(Option<PaneLiveness>),
    /// What the thread's durable files say about `NATIVE`.
    History(&'static str),
    Herdr,
    NoThread,
}

fn write_history(root: &std::path::Path, channel: u64, history: &str) -> std::path::PathBuf {
    let transcript = root.join(format!("{channel}.jsonl"));
    std::fs::write(&transcript, "{}\n").unwrap();
    let source = source_id_for(NATIVE, &transcript).unwrap();
    let evidence = json!({"hook_event": "UserPromptSubmit", "received_at": chrono::Utc::now()});
    let verified = json!({"seq": 1, "channel_id": channel, "provider": "claude",
        "tmux_session": TMUX, "execution_nonce": "n", "old": null, "new": {"source": source},
        "cause": "same_session_verified", "parent_hint": null, "evidence": evidence,
        "committed_at": chrono::Utc::now(), "verified": true});
    let resume =
        json!({"parent": PARENT, "tmux": TMUX, "source": source, "offset": 0, "sha256": ""});
    let (dir, file, body) = match history {
        "verified" => (p5::BINDING_EVENTS_DIR, "log", verified),
        "unreadable" => (p5::BINDING_EVENTS_DIR, "log", json!("not a binding record")),
        "reserved" => ("runtime/claude_thread_resumes", "json", json!([resume])),
        _ => return transcript,
    };
    std::fs::create_dir_all(root.join(dir)).unwrap();
    let path = root.join(dir).join(format!("{channel}.{file}"));
    std::fs::write(path, format!("{body}\n")).unwrap();
    transcript
}

// Only a Claude turn headed for a gone pane in a reserved thread, whose stored session nothing
// verified, is started fresh; it then carries recent messages and is no longer a refused resume.
#[tokio::test]
async fn unverified_thread_cold_resume_starts_fresh() {
    let cases = [
        ("reply to a routine's process session", Turn::Reply),
        ("input joining a live pane", Turn::Pane(Some(Live))),
        ("pane that could not be read", Turn::Pane(Some(ProbeError))),
        ("turn without a pane", Turn::Pane(None)),
        ("Codex turn in a Claude thread", Turn::By(Codex)),
        ("hook-verified session", Turn::History("verified")),
        ("session with a resume frontier", Turn::History("reserved")),
        ("unreadable binding history", Turn::History("unreadable")),
        ("Herdr-hosted thread", Turn::Herdr),
        ("channel that is no reserved thread", Turn::NoThread),
    ];
    let root = crate::config::TestRuntimeRootGuard::new();
    p5::set_test_root(Some(root.path()));
    let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
    for (index, (name, turn)) in cases.into_iter().enumerate() {
        let (fresh, id) = (matches!(turn, Turn::Reply), 8_372_200 + index as u64);
        let (mut provider, mut pane, mut history) = (Claude, Some(DeadOrAbsent), "");
        let (child, herdr) = (!matches!(turn, Turn::NoThread), matches!(turn, Turn::Herdr));
        match turn {
            Turn::By(other) => provider = other,
            Turn::Pane(other) => pane = other,
            Turn::History(other) => history = other,
            Turn::Reply | Turn::Herdr | Turn::NoThread => {}
        }
        let channel = ChannelId::new(id);
        let _policy = child.then(|| thread_child(id, PARENT));
        let hosts = || crate::config::session_hosts::force_for_test(Some("node"), &[(id, "node")]);
        let _hosts = herdr.then(hosts);
        let _pane = pane.map(|liveness| Pane::set(TMUX, liveness));
        let transcript = write_history(root.path(), id, history);
        assert_eq!(claude_thread::launch_policy(id).is_some(), child, "{name}");
        crate::services::discord::host_defer_gate::tests::map_channel(&shared, channel, "t").await;
        let stored = || Some(NATIVE.to_string());
        let mut core = shared.core.lock().await;
        core.sessions.get_mut(&channel).unwrap().session_id = stored();
        drop(core);
        let (mut session, mut memento, mut reason) = (stored(), true, "before");
        // The same person sends again, and the session row still names the session.
        for send in 0..2 {
            if send == 1 {
                session = stored();
            }
            let target = (pane.map(|_| TMUX), None);
            let state = prep::Restore {
                selector_generation: None,
                session_id: &mut session,
                memento_context_loaded: &mut memento,
                reason: &mut reason,
                cleared: false,
                session_key: target.1,
                tmux: target.0,
            };
            prep::restore(&shared, &provider, channel, state).await;
            super::apply(
                &shared,
                &provider,
                channel,
                target,
                super::Selected {
                    session_id: &mut session,
                    memento_context_loaded: &mut memento,
                    reason: &mut reason,
                },
            )
            .await;
        }
        let kept = (!fresh).then_some(NATIVE);
        let code = if fresh { REASON } else { "before" };
        assert_eq!(
            (session.as_deref(), reason, memento),
            (kept, code, !fresh),
            "{name}"
        );
        let cached = shared.core.lock().await.sessions[&channel]
            .session_id
            .clone();
        assert_eq!(cached.as_deref(), kept, "{name}");
        let profile = DispatchProfile::Full;
        let selected = session.as_deref();
        let none = None::<&()>;
        let recent = load_channel_recent_context(
            None, channel, selected, false, false, false, profile, None, none, false,
        );
        let gate = if fresh {
            "postgres_unavailable;pairs=0"
        } else {
            "resumed_session;pairs=0"
        };
        assert_eq!(recent.await.unwrap().audit_reason, gate, "{name}");
        if fresh {
            crate::services::discord::terminal_delivery_custody::install_dl_ports_for_tests();
            let cold = ResumePane::Cold;
            let refused = claude_thread::reserve_resume(id, TMUX, NATIVE, &transcript, cold);
            assert!(refused.unwrap_err().contains("has no verified binding"));
        }
        let notices = fresh_notice::posted_for_tests(NATIVE);
        assert_eq!(
            notices, 1,
            "one notice for the replaced session, none for {name}"
        );
    }
}

#[tokio::test]
async fn unverified_thread_first_prompt_keeps_the_failed_native_id_pg() -> anyhow::Result<()> {
    use crate::db::session_transcripts::{
        NativeTranscriptWrite, capture_native_transcript_revision, clear_fence_pg_tests::entry,
        fetch_recent_channel_prompt_context, persist_native_completion_cas_db,
    };

    let host = crate::config::pin_runtime_host_for_test();
    let cwd = host.root.path();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    p5::set_test_root(Some(cwd));
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let channel = ChannelId::new(8_452_013);
    let native = "8452aaaa-0000-4000-8000-000000000001";
    let key = crate::services::discord::adk_session::build_namespaced_session_key(
        &shared.token_hash,
        &Claude,
        TMUX,
    );
    let project = crate::services::claude_tui::transcript_tail::claude_project_dir_for_cwd(
        cwd,
        Some(host.claude_home.path()),
    )
    .map_err(anyhow::Error::msg)?;
    std::fs::create_dir_all(&project)?;
    let transcript = project.join(format!("{native}.jsonl"));
    std::fs::write(&transcript, "{}")?;
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, claude_session_id, cwd)
                 VALUES ($1, 'claude', 'idle', $2, $3)",
    )
    .bind(&key)
    .bind(NATIVE)
    .bind(cwd.to_string_lossy().into_owned())
    .execute(&pool)
    .await?;
    let id = channel.get().to_string();
    sqlx::query(
        "INSERT INTO session_transcripts (turn_id, channel_id, user_message, assistant_message)
                 VALUES ('one', $1, 'q', 'a'), ('two', $1, 'q', 'b'), ('three', $1, 'q', 'c')",
    )
    .bind(&id)
    .execute(&pool)
    .await?;
    let _policy = thread_child(channel.get(), PARENT);
    let _pane = Pane::set(TMUX, DeadOrAbsent);
    crate::services::discord::host_defer_gate::tests::map_channel(&shared, channel, "t").await;
    let (mut session, mut memento, mut reason) = (Some(native.to_owned()), true, "before");
    let target = (Some(TMUX), Some(key.as_str()));
    let restore = prep::Restore {
        selector_generation: None,
        session_id: &mut session,
        memento_context_loaded: &mut memento,
        reason: &mut reason,
        cleared: false,
        session_key: target.1,
        tmux: target.0,
    };
    let started = chrono::Utc::now().timestamp_millis();
    prep::restore(&shared, &Claude, channel, restore).await;
    let selected = super::Selected {
        session_id: &mut session,
        memento_context_loaded: &mut memento,
        reason: &mut reason,
    };
    super::apply(&shared, &Claude, channel, target, selected).await;
    assert_eq!((reason, session.as_deref()), (REASON, None));
    let profile = DispatchProfile::Full;
    let pg = Some(&pool);
    let none = None::<&()>;
    let recent = load_channel_recent_context(
        pg, channel, None, false, false, false, profile, None, none, false,
    );
    let recent = recent.await.unwrap();
    let prompt = super::super::turn_context::TurnContext {
        provider: &Claude,
        session_id: None,
        uploads: &[],
        trigger: None,
        reply: None,
        recent: Some(&recent),
        knowledge: None,
        author_name: "author",
        author_id: poise::serenity_prelude::UserId::new(10),
        user_input: "follow up".into(),
    }
    .build();
    let path = transcript.canonicalize()?;
    assert!(prompt.contains(&format!(
        "provider=claude session_id={native} path={path:?}"
    )));
    let audit = "resume_failed;pairs=3;previous_session=true";
    assert_eq!(recent.audit_reason, audit);
    let answer = entry("resume-answer", &id, started);
    let text = answer.assistant_message;
    let expected = capture_native_transcript_revision(&pool, answer.turn_id, &id).await?;
    assert_eq!(
        persist_native_completion_cas_db(pg, answer, true, &expected).await?,
        NativeTranscriptWrite::Committed
    );
    let (pairs, pending) = fetch_recent_channel_prompt_context(&pool, &id, 3).await?;
    assert!(pending.is_none());
    let answers: Vec<_> = pairs
        .iter()
        .map(|pair| pair.assistant_message.as_str())
        .collect();
    assert_eq!(answers, ["b", "c", text]);
    pool.close().await;
    db.drop().await;
    Ok(())
}

async fn selector_api(pool: &sqlx::PgPool) -> (u16, tokio::task::JoinHandle<()>) {
    let broadcast_tx = crate::eventbus::new_broadcast();
    let state = crate::app_state::AppState::<()> {
        pg_pool: Some(pool.clone()),
        config: Default::default(),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: None,
        cluster_instance_id: None,
    };
    let app = axum::Router::new()
        .route(
            "/api/dispatched-sessions/claude-session-id",
            axum::routing::get(crate::services::dispatched_sessions::get_claude_session_id::<()>),
        )
        .route(
            "/api/dispatched-sessions/webhook",
            axum::routing::post(
                crate::services::dispatched_sessions::hook_session_with_query::<()>,
            ),
        )
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (
        port,
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }),
    )
}

#[test]
fn restore_and_expiry_keep_colliding_channels_and_bindings_separate_pg() {
    use crate::services::discord::previous_provider_session::{ExpiryTarget, expire_before_resume};
    use crate::services::discord::session_runtime::restore_cwd::restore_session_cwd_from_db;
    use crate::services::discord::{
        adk_session, internal_api, make_shared_data_for_tests_with_storage,
    };
    use crate::services::tui_prompt_dedupe as bindings;

    enum Source {
        Primary,
        Legacy,
        Binding,
    }
    use Source::*;
    let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let host = crate::config::test_env::pin_runtime_host_with_lock(lock);
    let cwd = host.root.path();
    let _home = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", cwd);
    let _tmux = crate::services::provider_teardown::test_support::FakeTmux::install("-");
    bindings::run_serial_test(async {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let (port, server) = selector_api(&pool).await;
        let provider = ProviderKind::Claude;
        let hash = shared.token_hash.as_str();
        let other = ChannelId::new(9_804_011);
        let stored_cwd = cwd.join("stored");
        std::fs::create_dir(&stored_cwd).unwrap();
        let stored_path = stored_cwd.to_str().unwrap();
        let mut failures = Vec::new();
        let cases = [
            ("owner", None, hash, "claude", Primary, true),
            ("legacy", None, hash, "claude", Legacy, true),
            ("channel", Some(other), hash, "claude", Primary, false),
            ("fallback", Some(other), hash, "claude", Legacy, false),
            ("token", None, "other-bot", "claude", Primary, false),
            ("provider", None, hash, "codex", Binding, false),
            ("binding", Some(other), hash, "claude", Binding, false),
            ("live", None, hash, "claude", Binding, true),
        ];
        for (i, (case, requester, token, stored_provider, source, owned)) in
            cases.into_iter().enumerate()
        {
            let owner = ChannelId::new(9_804_020 + i as u64);
            let channel = requester.unwrap_or(owner);
            let name = format!("expiry-{case}");
            let logical = provider.build_tmux_session_name(&name);
            let key = adk_session::build_namespaced_session_key(token, &provider, &logical);
            let row_key = if matches!(source, Legacy) {
                adk_session::build_legacy_session_key(&logical)
            } else {
                key.clone()
            };
            let native = uuid::Uuid::new_v4().to_string();
            let selector = (!matches!(source, Binding)).then_some(native.as_str());
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, status, discord_token_hash, channel_id, cwd, claude_session_id)
                 VALUES ($1, $2, 'idle', $3, $4, $5, $6)",
            )
            .bind(&row_key)
            .bind(stored_provider)
            .bind(token)
            .bind(owner.to_string())
            .bind(stored_path)
            .bind(selector)
            .execute(&pool)
            .await
            .unwrap();
            if matches!(source, Binding) {
                let path = stored_cwd.join(format!("{native}.jsonl"));
                std::fs::write(&path, "{}\n").unwrap();
                bindings::register_tmux_runtime_binding(
                    &logical,
                    bindings::TuiRuntimeBinding {
                        runtime_kind: ClaudeTui,
                        output_path: path.display().to_string(),
                        relay_output_path: None,
                        input_fifo_path: None,
                        session_id: Some(native.clone()),
                        last_offset: 0,
                        relay_last_offset: None,
                    },
                );
            }
            let row = || {
                sqlx::query_scalar::<_, serde_json::Value>(
                    "SELECT to_jsonb(s) FROM sessions s WHERE session_key = $1",
                )
                .bind(&row_key)
                .fetch_one(&pool)
            };
            let before = row().await.unwrap();
            let restored_cwd = restore_session_cwd_from_db(
                Some(&pool),
                hash,
                &provider,
                &name,
                channel.get(),
                None,
            )
            .await;
            let transition = shared
                .session_transition_locks
                .acquire(channel)
                .await
                .unwrap();
            let (mut session, mut memento, mut reason) = (None, false, "resume");
            let mut state = prep::Restore {
                selector_generation: None,
                session_id: &mut session,
                memento_context_loaded: &mut memento,
                reason: &mut reason,
                cleared: false,
                session_key: Some(&key),
                tmux: Some(&logical),
            };
            internal_api::with_scoped_for_tests(
                port,
                Some(pool.clone()),
                prep::restore_cached(&shared, &provider, channel, &mut state),
            )
            .await;
            let expired = expire_before_resume(
                &shared,
                &provider,
                channel,
                ExpiryTarget {
                    cwd: cwd.to_str().unwrap(),
                    key: Some(&key),
                    logical: Some(&logical),
                    transition: &transition,
                    current: None,
                    queued: None,
                },
                (&mut session, &mut memento, &mut reason),
            )
            .await;
            if matches!(source, Binding) {
                bindings::clear_tmux_runtime_binding(&logical);
            }
            if !owned {
                assert_eq!(row().await.unwrap(), before, "{case}");
            }
            assert_eq!(
                restored_cwd.as_ref().map(|c| c.path.as_str()),
                owned.then_some(stored_path),
                "{case}"
            );
            if session != owned.then_some(native) || expired != Ok(false) {
                failures.push((case, session, expired));
            }
        }
        server.abort();
        pool.close().await;
        db.drop().await;
        assert!(
            failures.is_empty(),
            "unexpected resume outcomes: {failures:?}"
        );
    });
}

#[tokio::test]
async fn expiry_accepts_only_its_current_uncancelled_token() {
    use crate::domain::ids::{ChannelId, MessageId, UserId};
    use crate::services::provider::CancelToken;
    use crate::services::turn_orchestrator::ChannelMailboxRegistry;
    use std::sync::{Arc, atomic::Ordering};
    let mailbox = ChannelMailboxRegistry::default().handle(ChannelId::new(42));
    let current = Arc::new(CancelToken::new());
    let other = Arc::new(CancelToken::new());
    assert!(super::ExpiryTurn::quiet_input(
        &mailbox.snapshot().await,
        None
    ));
    assert!(
        mailbox
            .try_start_turn(current.clone(), UserId::new(7), MessageId::new(42))
            .await
    );
    let observed = mailbox.snapshot().await;
    assert!(!super::ExpiryTurn::quiet_input(&observed, None));
    assert!(!super::ExpiryTurn::quiet_input(&observed, Some(&other)));
    assert!(super::ExpiryTurn::quiet_input(&observed, Some(&current)));
    current.cancelled.store(true, Ordering::Release);
    assert!(!super::ExpiryTurn::quiet_input(&observed, Some(&current)));
}

#[test]
fn expired_turn_cannot_take_a_reappeared_or_unverified_host() {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedObservation, HostedState, test_support,
    };
    use crate::services::turn_host::{
        HostedRefusal, HostedTurnPlan, TurnHost, permits_cold_dispatch,
    };
    let plan = |row| {
        TurnHost::Hosted(Box::new(HostedTurnPlan {
            host: crate::services::session_host::HostKind::HerdrCore,
            endpoint: crate::services::hosted_launch::HostedLaunchEndpoint {
                execution_node: "fixture-node".into(),
                config_key: "fixture".into(),
                socket_addr: "/tmp/fixture-hosted.sock".into(),
                session_name: "fixture".into(),
            },
            row,
            bootstrap: false,
        }))
    };
    let observe = |state| {
        HostedObservation::known_fixture(test_support::record(
            &test_support::owner("42"),
            "fixture",
            state,
        ))
    };
    let unknown = HostedObservation::for_test(10, Some(serde_json::json!({"unknown": true})));
    assert!(permits_cold_dispatch(&TurnHost::NonTerminal));
    assert!(permits_cold_dispatch(&plan(None)));
    assert!(permits_cold_dispatch(&plan(Some(observe(
        HostedState::Retired
    )))));
    assert!(!permits_cold_dispatch(&plan(Some(observe(
        HostedState::Bound
    )))));
    assert!(!permits_cold_dispatch(&plan(Some(unknown))));
    assert!(!permits_cold_dispatch(&TurnHost::Refused(
        HostedRefusal::HostUnconfigured
    )));
}

#[cfg(unix)]
#[test]
fn expired_live_hosted_cannot_close_or_retire_without_terminate_opt_in() {
    use crate::services::termination_audit::host_terminate::CloseAuthority;
    assert!(!CloseAuthority::expiry_switch_permits_for_test(Some(false)));
    assert!(CloseAuthority::expiry_switch_permits_for_test(None));
    assert!(CloseAuthority::expiry_switch_permits_for_test(Some(true)));
    assert_eq!(
        super::retained_expiry_reason("expired_hosted_termination_disabled"),
        Some("termination_disabled"),
    );
    assert_eq!(
        super::retained_expiry_reason("expired_hosted_not_closed"),
        Some("live_pane_retained")
    );
    assert_eq!(
        super::retained_expiry_reason("expired_hosted_retirement_changed"),
        None
    );
}

#[cfg(unix)]
#[tokio::test]
async fn expiry_preparation_expires_only_old_native_sessions() {
    use super::{EXPIRED, ExpiryTarget, expire_before_resume};
    use crate::domain::ids::ChannelId;
    use crate::domain::provider::ProviderKind;
    use std::fs::{self, File};
    use std::time::{Duration, SystemTime};

    let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let homes = crate::config::test_env::pin_runtime_host_with_lock(lock);
    let cwd = homes.root.path().canonicalize().unwrap();
    let codex_home = std::env::var_os("CODEX_HOME")
        .map(std::path::PathBuf::from)
        .unwrap();
    let _home = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &cwd);
    let backup = cwd.join(".adk/profiles/codex/backup");
    for dir in ["sessions", "archived_sessions"] {
        fs::create_dir_all(backup.join(dir)).unwrap();
    }
    let now = SystemTime::now();
    for (index, provider) in [ProviderKind::Claude, ProviderKind::Codex]
        .into_iter()
        .enumerate()
    {
        let shared = crate::services::chat::make_shared_data_for_tests_with_storage(None);
        let channel = ChannelId::new(9_299_012_345 + index as u64);
        let logical = format!("fixture-expiry-{index}-{}", uuid::Uuid::new_v4());
        let transition = shared
            .session_transition_locks
            .acquire(channel)
            .await
            .unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let path = match provider {
            ProviderKind::Claude => {
                crate::services::claude_tui::transcript_tail::claude_transcript_path_candidates(
                    &cwd,
                    &id,
                    Some(homes.claude_home.path()),
                )
                .unwrap()
                .into_iter()
                .next()
                .unwrap()
            }
            ProviderKind::Codex => codex_home
                .join("sessions")
                .join(format!("rollout-2026-01-01T00-00-00-{id}.jsonl")),
            _ => unreachable!(),
        };
        if provider == ProviderKind::Codex {
            fs::create_dir_all(codex_home.join("archived_sessions")).unwrap();
            let org = crate::services::chat::runtime_store::org_schema_path().unwrap();
            fs::create_dir_all(org.parent().unwrap()).unwrap();
            fs::write(
                org,
                serde_yaml::to_string(&serde_json::json!({
                    "version": 1, "agents": {},
                    "provider_auth_profiles": {"backup": {"provider": "codex", "home": backup}},
                    "provider_auth_fallbacks": {"codex": {"fallback_profile": "backup"}}
                }))
                .unwrap(),
            )
            .unwrap();
        }
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        for age_hours in [Some(47), Some(49), None] {
            if let Some(hours) = age_hours {
                let start = serde_json::json!({
                    "type": "session_meta",
                    "payload": {"id": id, "cwd": cwd}
                });
                fs::write(&path, format!("{start}\n")).unwrap();
                File::open(&path)
                    .unwrap()
                    .set_modified(now - Duration::from_secs(hours * 3600))
                    .unwrap();
            } else {
                fs::remove_file(&path).unwrap();
            }
            if provider == ProviderKind::Codex && age_hours == Some(47) {
                fs::rename(
                    &path,
                    backup.join("sessions").join(path.file_name().unwrap()),
                )
                .unwrap();
            }
            if provider == ProviderKind::Codex && age_hours == Some(49) {
                fs::remove_file(backup.join("sessions").join(path.file_name().unwrap())).unwrap();
            }
            let (mut session, mut memento, mut reason) = (Some(id.clone()), true, "fixture");
            let result = expire_before_resume(
                &shared,
                &provider,
                channel,
                ExpiryTarget {
                    cutoff: None,
                    notice: &mut false,
                    mode: crate::services::turn_host::ExecutionMode::NonTerminal,
                    cwd: cwd.to_str().unwrap(),
                    key: None,
                    logical: Some(&logical),
                    transition: &transition,
                    current: None,
                },
                (&mut session, &mut memento, &mut reason),
            )
            .await;
            if age_hours != Some(49) {
                assert_eq!(result, Ok(false), "{provider:?}");
                assert_eq!(
                    (session.as_deref(), memento, reason),
                    (Some(id.as_str()), true, "fixture")
                );
            } else {
                assert_eq!(result, Ok(true), "{provider:?} {age_hours:?}");
                assert_eq!((session, memento, reason), (None, false, EXPIRED));
            }
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn expiry_ignores_foreign_rows_but_rejects_a_replaced_selector_pg() -> anyhow::Result<()> {
    use super::{ChannelId, EXPIRED, ExpiryTarget, ProviderKind, expire_before_resume};
    use crate::services::chat::{adk_session, make_shared_data_for_tests_with_storage};
    use crate::services::claude_tui::transcript_tail::claude_project_dir_for_cwd;
    use std::time::{Duration, SystemTime};

    let host = crate::config::pin_runtime_host_for_test();
    let cwd = host.root.path().canonicalize()?;
    let _home = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &cwd);
    let dir = claude_project_dir_for_cwd(&cwd, Some(host.claude_home.path()))
        .map_err(anyhow::Error::msg)?;
    std::fs::create_dir_all(&dir)?;
    let [old, fresh, other_old] = [8, 1, 8].map(|days| {
        let id = uuid::Uuid::new_v4().to_string();
        let file = std::fs::File::create(dir.join(format!("{id}.jsonl"))).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(days * 86_400))
            .unwrap();
        id
    });
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let [owner, other] = [9_804_001, 9_804_002].map(ChannelId::new);
    let _screen = crate::config::session_hosts::screen_test_support::Screen::new([
        (owner.get(), "claude"),
        (other.get(), "claude"),
    ]);
    let logical = format!("fixture-expiry-{}", uuid::Uuid::new_v4());
    let key = adk_session::build_namespaced_session_key(
        &shared.token_hash,
        &ProviderKind::Claude,
        &logical,
    );
    let cwd = cwd.to_str().unwrap();
    let row: i64 = sqlx::query_scalar(
        "INSERT INTO sessions (session_key, provider, status, channel_id, cwd, claude_session_id)
         VALUES ($1, 'claude', 'idle', $2, $3, $4) RETURNING id",
    )
    .bind(&key)
    .bind(owner.to_string())
    .bind(cwd)
    .bind(&old)
    .fetch_one(&pool)
    .await?;
    let expire = async |channel, key: &str, mut session: Option<String>| {
        let transition = shared
            .session_transition_locks
            .acquire(channel)
            .await
            .unwrap();
        let (mut memento, mut reason) = (true, "resume");
        let result = expire_before_resume(
            &shared,
            &ProviderKind::Claude,
            channel,
            ExpiryTarget {
                cutoff: None,
                notice: &mut false,
                mode: crate::services::turn_host::ExecutionMode::NonTerminal,
                cwd,
                key: Some(key),
                logical: Some(&logical),
                transition: &transition,
                current: None,
            },
            (&mut session, &mut memento, &mut reason),
        )
        .await;
        (result, session, memento, reason)
    };
    let empty = expire(other, &key, None).await;
    let active = expire(other, &key, Some(fresh.clone())).await;
    let memory_only = expire(other, &key, Some(other_old)).await;
    let expired = expire(owner, &key, Some(old.clone())).await;
    sqlx::query(
        "UPDATE sessions
         SET cwd = $2,
             claude_session_id = $3,
             raw_provider_session_id = $3,
             claude_session_id_recorded_at = CASE
               WHEN claude_session_id IS DISTINCT FROM $3 THEN NOW()
               ELSE COALESCE(claude_session_id_recorded_at, NOW())
             END
         WHERE id = $1",
    )
    .bind(row)
    .bind(cwd)
    .bind(&fresh)
    .execute(&pool)
    .await?;
    let replaced = expire(owner, &key, Some(old.clone())).await;
    let legacy_key = adk_session::build_legacy_session_key(&logical);
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, channel_id, discord_token_hash, cwd, claude_session_id)
         VALUES ($1, 'claude', 'idle', $2, 'other-bot', $3, $4)",
    )
    .bind(&legacy_key)
    .bind(owner.to_string())
    .bind(cwd)
    .bind(&old)
    .execute(&pool)
    .await?;
    let foreign_bot = expire(owner, &legacy_key, None).await;
    pool.close().await;
    db.drop().await;
    assert_eq!(expired, (Ok(true), None, false, EXPIRED));
    assert_eq!(memory_only, (Ok(true), None, false, EXPIRED));
    assert_eq!(foreign_bot, (Ok(false), None, true, "resume"));
    assert_eq!(
        replaced,
        (
            Err("expired_session_selector_changed"),
            Some(old),
            true,
            "resume"
        )
    );
    assert_eq!(
        [empty, active],
        [
            (Ok(false), None, true, "resume"),
            (Ok(false), Some(fresh), true, "resume")
        ]
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn live_expiry_needs_exact_old_source_and_idle_host_evidence() {
    use super::StoredExpiry;
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedState,
        test_support::{location, owner, record},
    };
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::watch::activity::tests::BindingRoot;
    use crate::services::session_host::session_fixture_tests::{
        KEY, NODE, PANE, SESSION, SessionFixture,
    };
    use crate::services::tui_o::shadow::binding_reader::source_id_for;
    use crate::services::tui_prompt_dedupe::{
        binding_context::{BindingContext, PreparedIncarnation},
        binding_events::{self as p5, BindingCause, BindingEvent, BindingEvidence, BindingTarget},
    };
    use serde_json::json;
    use std::fs::{self, File};
    use std::time::{Duration, SystemTime};

    let homes = crate::config::pin_runtime_host_for_test();
    let runtime = crate::config::runtime_root().unwrap();
    let _bindings = BindingRoot::enter(&runtime);
    let rig = SessionFixture::start();
    let _registry = rig.register();
    let worker_root = runtime.clone();
    let install = rig.thread_installer();
    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(move || {
            install();
            p5::set_test_root(Some(&worker_root));
        })
        .build()
        .unwrap();
    let cwd = homes.root.path().canonicalize().unwrap();
    let directory = runtime.join(p5::BINDING_EVENTS_DIR);
    fs::create_dir_all(&directory).unwrap();
    let now = SystemTime::now();
    let at = chrono::Utc::now() - chrono::Duration::days(8);
    for (index, provider) in [ProviderKind::Claude, ProviderKind::Codex]
        .into_iter()
        .enumerate()
    {
        let native = uuid::Uuid::new_v4().to_string();
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let logical = format!("fixture-live-expiry-{index}-{nonce}");
        let channel = 9_299_012_349 + index as u64;
        let (path, root, rows) = match provider {
            ProviderKind::Claude => {
                let home = homes.claude_home.path();
                let path = crate::services::claude_tui::transcript_tail::claude_transcript_path_candidates(
                    &cwd, &native, Some(home),
                ).unwrap().into_iter().next().unwrap();
                let padding = json!({"type":"file-history-snapshot","sessionId":native,
                    "padding":"x".repeat(16 * 1024)});
                let prompt = json!({"type":"user","uuid":"fixture-input","sessionId":native,
                    "timestamp":at,"message":{"content":"input"}});
                let done = json!({"type":"system","subtype":"turn_duration","sessionId":native});
                let filler = format!("{padding}\n").repeat(257);
                (
                    path,
                    home.join("projects"),
                    format!("{filler}{prompt}\n{done}\n"),
                )
            }
            ProviderKind::Codex => {
                let home = std::env::var_os("CODEX_HOME")
                    .map(std::path::PathBuf::from)
                    .unwrap();
                let root = home.join("sessions");
                let path = root.join(format!("rollout-2026-01-01T00-00-00-{native}.jsonl"));
                let meta = json!({"type":"session_meta","payload":{"id":native,"cwd":cwd}});
                let turn = |kind: &str| {
                    json!({"type":"event_msg","timestamp":at,
                    "payload":{"type":kind,"turn_id":"t1","root_turn_id":"t1"}})
                };
                let start = turn("task_started");
                let end = turn("task_complete");
                (path, root, format!("{meta}\n{start}\n{end}\n"))
            }
            _ => unreachable!(),
        };
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &rows).unwrap();
        File::open(&path)
            .unwrap()
            .set_modified(now - Duration::from_secs(8 * 86_400))
            .unwrap();
        let source = source_id_for(&native, &path).unwrap();
        PreparedIncarnation::create(BindingContext {
            schema: 1,
            provider: provider.as_str().into(),
            created_at: at,
            execution_nonce: nonce.clone(),
            tmux_session: logical.clone(),
            channel_id: Some(channel),
            owner_runtime_root: runtime.display().to_string(),
            host: None,
            expected_native_session_id: Some(native.clone()),
            launch_mode: "fresh".into(),
            provider_root: Some(root),
            first_prompt_digest: None,
            source_policy: None,
            resume_start: None,
        })
        .unwrap();
        let mut event = serde_json::to_value(BindingEvent {
            seq: 1,
            channel_id: channel,
            provider: provider.as_str().into(),
            tmux_session: logical.clone(),
            execution_nonce: Some(nonce.clone()),
            old: None,
            new: BindingTarget::Source(source),
            cause: BindingCause::Startup,
            parent_hint: None,
            evidence: BindingEvidence {
                hook_event: Some("session_start".into()),
                received_at: at,
            },
            committed_at: at,
        })
        .unwrap();
        event["verified"] = json!(provider == ProviderKind::Claude);
        fs::write(
            directory.join(format!("{channel}.log")),
            format!("{event}\n"),
        )
        .unwrap();

        let capture = || {
            StoredExpiry::capture(
                provider.clone(),
                vec![cwd.display().to_string()],
                native.clone(),
                crate::domain::ids::ChannelId::new(channel),
                logical.clone(),
            )
        };
        let bound = |nonce: &str| {
            let mut owner = owner(&channel.to_string());
            owner.provider = provider.as_str().into();
            owner.logical_key = logical.clone();
            owner.owner_node = NODE.into();
            owner.runtime_root = runtime.display().to_string();
            let mut row = record(&owner, nonce, HostedState::Bound);
            let mut place = location(PANE);
            place.host = rig.core.kind().as_str().into();
            place.execution_node = NODE.into();
            place.endpoint_config_key = KEY.into();
            place.socket_addr = rig.socket().display().to_string();
            place.named_session = SESSION.into();
            row.location = Some(place);
            let mut expected = rig.expected(nonce);
            expected.binding_provider = owner.provider;
            row.expected = Some(expected);
            row
        };
        let idle = |evidence: &StoredExpiry, nonce: &str| {
            let evidence = evidence.clone();
            let (row, provider) = (bound(nonce), provider.clone());
            async move {
                evidence
                    .bound_idle(&row, provider, crate::domain::ids::ChannelId::new(channel))
                    .await
            }
        };
        if provider == ProviderKind::Claude {
            assert!(rows.len() > 4 * 1024 * 1024);
        }
        let old = executor.block_on(capture()).unwrap();
        assert_eq!(old.0[0].1.as_ref().unwrap().path(), path.as_path());
        assert!(!executor.block_on(idle(&old, "different-execution")));
        assert!(
            executor.block_on(idle(&old, &nonce)),
            "expired idle {provider:?}"
        );
        fs::write(&path, &rows).unwrap();
        assert!(!executor.block_on(idle(&old, &nonce)));
        fs::remove_file(&path).unwrap();
        assert!(executor.block_on(capture()).is_none());
        assert!(!old.still_expired());
    }
}

#[cfg(unix)]
fn agy_transcript(home: &std::path::Path, id: &str) -> std::path::PathBuf {
    home.join(".gemini/antigravity-acp/brain")
        .join(id)
        .join(".system_generated/logs/transcript.jsonl")
}

#[tokio::test]
async fn an_expired_direct_stream_is_not_resumed_in_interactive_mode_pg() -> anyhow::Result<()> {
    direct_expiry(IdleCase::Thread).await
}

#[tokio::test]
async fn idle_scan_card_rejection_does_not_block_thread_input_pg() -> anyhow::Result<()> {
    direct_expiry(IdleCase::Rejected).await
}

#[cfg(unix)]
#[tokio::test]
async fn idle_scan_accepts_the_single_node_owner_pg() -> anyhow::Result<()> {
    let name = concat!(
        module_path!(),
        "::idle_scan_accepts_the_single_node_owner_pg"
    );
    if !crate::services::chat::test_fixtures::recorder::api_child(name, env!("CARGO_CRATE_NAME")) {
        return Ok(());
    }
    crate::services::platform::SELF_INSTANCE_ID
        .set("single-node".into())
        .unwrap();
    direct_expiry(IdleCase::Single).await
}

#[tokio::test]
async fn idle_scan_posts_once_without_input_and_survives_restart_pg() -> anyhow::Result<()> {
    direct_expiry(IdleCase::Channel).await
}

#[cfg(unix)]
#[tokio::test]
async fn idle_scan_retires_a_bound_direct_stream_without_a_terminal_pg() -> anyhow::Result<()> {
    direct_expiry(IdleCase::Bound).await
}

#[tokio::test]
async fn idle_scan_keeps_a_conversation_with_a_waiting_message_pg() -> anyhow::Result<()> {
    direct_expiry(IdleCase::Waiting).await
}

enum IdleCase {
    Thread,
    Rejected,
    Channel,
    #[cfg(unix)]
    Bound,
    #[cfg(unix)]
    Single,
    Waiting,
}

async fn direct_expiry(case: IdleCase) -> anyhow::Result<()> {
    use super::{ChannelId, ExpiryTarget, ProviderKind, expire_before_resume};
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
    use crate::services::chat::agy_delivery::recorded_resume_selector;
    use crate::services::chat::runtime_store::channel_prefs::{
        change_surface, restore_direct_mode,
    };
    use crate::services::chat::{adk_session, make_shared_data_for_tests_with_storage};
    use crate::services::session_host::terminal_choice::Mode;
    use crate::services::turn_host::{ExecutionMode, expected_owner};
    use std::time::{Duration, SystemTime};

    let homes = crate::config::pin_runtime_host_for_test();
    let cwd = homes.root.path().canonicalize()?;
    let _node = crate::config::session_hosts::force_for_test(Some("test-node"), &[]);
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    std::sync::Arc::get_mut(&mut shared)
        .unwrap()
        .runtime_ports
        .messenger = |_| crate::services::chat::shared_state::Messenger {
        post_url: crate::services::chat::messenger::post_url,
        archive_threads: |_, _| {},
        ..crate::services::chat::messenger::DISCORD_MESSENGER
    };
    let provider = ProviderKind::Claude;
    let scheduled = !matches!(
        case,
        IdleCase::Thread | IdleCase::Rejected | IdleCase::Waiting
    );
    let channel = ChannelId::new(match case {
        IdleCase::Thread => 11_360_490,
        IdleCase::Channel => 11_360_491,
        IdleCase::Waiting => 11_360_492,
        IdleCase::Rejected => 11_360_493,
        #[cfg(unix)]
        IdleCase::Single => 11_360_494,
        #[cfg(unix)]
        IdleCase::Bound => 11_360_495,
    });
    use crate::services::chat::{
        state::test_rest,
        test_fixtures::discord_http::{MockDiscord, message_json},
    };
    let discord = if matches!(case, IdleCase::Thread) {
        MockDiscord::start_with_request(move |_, _, body| {
            let card = String::from_utf8_lossy(body).contains("/resume");
            async move {
                if card {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Some((
                    200,
                    message_json(
                        if card { 51 } else { 52 },
                        channel.get(),
                        99,
                        "",
                        "2026-10-02T00:00:00+00:00",
                    ),
                ))
            }
        })
        .await
    } else {
        MockDiscord::channel_with_first_post_error(
            channel.get(),
            matches!(case, IdleCase::Rejected),
        )
        .await
    };
    let _rest = test_rest::install(discord.http.clone());
    change_surface(&pool, channel.get(), |saved| {
        saved.mode = Some(Mode::Stream)
    })
    .await
    .map_err(anyhow::Error::msg)?;
    restore_direct_mode(&pool, channel.get())
        .await
        .map_err(anyhow::Error::msg)?;
    let logical = "fixture-direct-expiry";
    let key = adk_session::build_namespaced_session_key(&shared.token_hash, &provider, logical);
    let owner = expected_owner(&provider, channel.get(), Some(&key)).unwrap();
    let mut record = test_support::record(
        &owner,
        &uuid::Uuid::new_v4().to_string(),
        HostedState::Retired,
    );
    record.location = None;
    record.direct = true;
    record.source_ref.initial_source = Some("fixture-relay".into());
    #[cfg(unix)]
    if matches!(case, IdleCase::Bound) {
        use crate::services::agy_acp::{
            lifecycle_tests::fake_launch,
            plan::RecordedStdio,
            relay::{Relay, launch::RelayLaunch},
        };
        let root = std::path::Path::new(&owner.runtime_root);
        let launch = RelayLaunch::prepare(
            &root.join("ar"),
            RecordedStdio {
                logical_channel: channel.get(), core: None, owner: owner.clone(),
                identity: crate::db::dispatched_session_canonical_identity::SessionIdentityKind::DiscordChannel,
                execution_nonce: record.execution_nonce.parse()?,
            },
            &fake_launch(&cwd, "uuid"), "fixture".into(), std::path::Path::new("/bin/false"),
        )?;
        let relay = Relay::create(launch.dir(), launch.header().clone())?;
        let child = tokio::process::Command::new("/bin/true")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        relay.run(child).await?;
        record.state = HostedState::Bound;
        record.source_ref.initial_source = launch.cancel_source();
        if cfg!(target_os = "linux") {
            record.expected.as_mut().unwrap().root.pid = 1;
        }
        crate::services::chat::agy_delivery::record_custody_scan(root, [channel.get()]);
    }
    let id = uuid::Uuid::new_v4().to_string();
    let dir = crate::services::claude_tui::transcript_tail::claude_project_dir_for_cwd(
        &cwd,
        Some(homes.claude_home.path()),
    )
    .map_err(anyhow::Error::msg)?;
    std::fs::create_dir_all(&dir)?;
    let file = std::fs::File::create(dir.join(format!("{id}.jsonl")))?;
    sqlx::query("INSERT INTO sessions (session_key,provider,status,identity_kind,discord_token_hash,channel_id,cwd,raw_provider_session_id,hosted_execution)
        VALUES ($1,'claude','idle','discord_channel',$2,$3,$4,$5,$6)")
        .bind(&key).bind(&shared.token_hash).bind(channel.to_string()).bind(cwd.to_str()).bind(&id).bind(test_support::wire(&record)).execute(&pool).await?;
    let resume = || {
        recorded_resume_selector(
            &pool,
            &provider,
            (homes.root.path(), &shared.token_hash),
            (channel.get(), Some(&key)),
        )
    };
    assert_eq!(resume().await.as_ref(), Some(&id));
    use super::IdleScan;
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    let since = SystemTime::now() - Duration::from_secs(2 * 3600);
    let scan = async |boot| {
        IdleScan {
            shared: &shared,
            boot,
        }
        .expire_idle_conversations(&pool, "test-node")
        .await
    };
    scan(since).await;
    assert_eq!(resume().await.as_ref(), Some(&id));
    file.set_modified(SystemTime::now() - Duration::from_secs(49 * 3600))?;
    let row: i64 = sqlx::query_scalar("SELECT id FROM sessions WHERE session_key=$1")
        .bind(&key)
        .fetch_one(&pool)
        .await?;
    let raw = channel.to_string();
    use crate::db::postgres::shared_config::{Setting, TERMINAL_MOVE};
    #[cfg(unix)]
    if matches!(case, IdleCase::Single) {
        use crate::db::session_transcripts::{
            RecentContextBoundary, RecentContextBoundaryKind, record_recent_context_boundary,
            without_context_restore,
        };
        let boundary = RecentContextBoundary {
            kind: RecentContextBoundaryKind::Cleared,
            previous_session: None,
        };
        without_context_restore(
            raw.clone(),
            record_recent_context_boundary(Some(&pool), &raw, &boundary),
        )
        .await?;
        sqlx::query("UPDATE sessions SET instance_id='single-node' WHERE session_key=$1")
            .bind(&key)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO intake_session_owners(provider,raw_channel_id,owner_instance_id,generation)
                     VALUES('claude',$1,'single-node',1)")
            .bind(channel.to_string()).execute(&pool).await?;
    }
    if matches!(case, IdleCase::Channel) {
        use crate::db::dispatched_sessions::hosted_execution::HostedObservation;
        use crate::db::session_transcripts::PreviousProviderSession;
        let observed = HostedObservation::retired_pg(&pool, row, &record)
            .await
            .unwrap();
        let previous = PreviousProviderSession {
            provider: provider.as_str().into(),
            session_id: id.clone(),
            path: None,
        };
        let moved = serde_json::json!({"host":"rex","provider":"claude","resume":{
            "original":null,"native_session":id,"operation":"terminal-switch","retired_nonce":"expired","required":true
        }}).to_string();
        Setting(TERMINAL_MOVE, &raw)
            .put(&pool, &moved, true)
            .await?;
        sqlx::query("INSERT INTO sessions(session_key,provider,status,identity_kind,discord_token_hash,channel_id)
            VALUES ('other-ai','codex','idle','discord_channel',$1,$2)")
            .bind(&shared.token_hash).bind(&raw).execute(&pool).await?;
        Setting("channel_ai", &raw)
            .put(&pool, r#"{"provider":"codex"}"#, true)
            .await?;
        assert_eq!(
            observed
                .set_resume_fence_pg(&pool, Some((&previous, true)))
                .await,
            Ok(false)
        );
        let changed: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM channel_session_clear_boundaries WHERE channel_id=$1 AND recent_context ? 'idle_row')")
            .bind(&raw).fetch_one(&pool).await?;
        assert!(!changed);
        assert_eq!(Setting(TERMINAL_MOVE, &raw).read(&pool).await?, Some(moved));
        scan(since).await;
        assert_eq!(resume().await.as_ref(), Some(&id));
        Setting("channel_ai", &raw)
            .put(&pool, r#"{"provider":"claude"}"#, true)
            .await?;
        sqlx::query("UPDATE sessions SET status='turn_active' WHERE session_key='other-ai'")
            .execute(&pool)
            .await?;
        scan(since).await;
        assert_eq!(resume().await.as_ref(), Some(&id));
        assert!(discord.every_write().is_empty());
        sqlx::query("UPDATE sessions SET status='idle' WHERE session_key='other-ai'")
            .execute(&pool)
            .await?;
    }
    if matches!(case, IdleCase::Waiting) {
        use crate::services::turn_orchestrator::test_support::queue_item;
        let mailbox = shared.mailbox(channel);
        mailbox
            .v2_ensure_channel(&shared.queue_persistence_context(&provider), channel)
            .await
            .unwrap();
        mailbox
            .v2_admit_ticket(
                queue_item(channel.get(), 17, 7, 1, "이어서 알려줘"),
                "ticket-17".into(),
            )
            .await
            .unwrap();
        scan(since).await;
        assert_eq!(resume().await.as_ref(), Some(&id));
        assert!(discord.every_write().is_empty());
        pool.close().await;
        db.drop().await;
        return Ok(());
    }
    scan(SystemTime::now()).await;
    IdleScan {
        shared: &shared,
        boot: since,
    }
    .expire_idle_conversations(&pool, "other-node")
    .await;
    if scheduled {
        use crate::domain::ids::{MessageId, UserId};
        use crate::services::{
            chat::mailbox_ops, provider::CancelToken, turn_orchestrator::ActiveTurnKind,
        };
        for kind in [ActiveTurnKind::Background, ActiveTurnKind::UserOrAgent] {
            let busy = make_shared_data_for_tests_with_storage(Some(pool.clone()));
            assert!(
                mailbox_ops::mailbox_try_start_turn_kinded(
                    &busy,
                    channel,
                    std::sync::Arc::new(CancelToken::new()),
                    UserId::new(1),
                    MessageId::new(2),
                    kind,
                )
                .await
            );
            IdleScan {
                shared: &busy,
                boot: since,
            }
            .expire_idle_conversations(&pool, "test-node")
            .await;
            assert_eq!(resume().await.as_ref(), Some(&id));
        }
    }
    {
        let _thread = force_relation_for_test(channel.get(), Relation::Child { parent: 42 });
        scan(since).await;
    }
    let transition = shared
        .session_transition_locks
        .acquire(channel)
        .await
        .unwrap();
    scan(since).await;
    assert_eq!(resume().await.as_ref(), Some(&id));
    assert!(discord.every_write().is_empty());
    if scheduled {
        drop(transition);
        let run = IdleScan {
            shared: &shared,
            boot: since,
        };
        {
            let _settings = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
            let mut settings = crate::config::snapshot()
                .as_deref()
                .cloned()
                .unwrap_or_default();
            settings.session_idle.new_session_hours = 1;
            crate::config_live_reload::install(settings);
            run.expire_idle_conversations(&pool, "test-node").await;
            assert_eq!(resume().await.as_ref(), Some(&id));
        }
        run.expire_idle_conversations(&pool, "test-node").await;
        assert_eq!(resume().await, None);
        scan(since).await;
        let restarted = make_shared_data_for_tests_with_storage(Some(pool.clone()));
        IdleScan {
            shared: &restarted,
            boot: since,
        }
        .expire_idle_conversations(&pool, "test-node")
        .await;
    } else {
        let _thread = force_relation_for_test(channel.get(), Relation::Child { parent: 42 });
        let (mut session, mut memento, mut reason) = (Some(id.clone()), true, "resume");
        let mut notice = false;
        let target = ExpiryTarget {
            cutoff: None,
            notice: &mut notice,
            mode: ExecutionMode::Interactive,
            cwd: cwd.to_str().unwrap(),
            key: Some(&key),
            logical: Some(logical),
            transition: &transition,
            current: None,
        };
        assert_eq!(
            expire_before_resume(
                &shared,
                &provider,
                channel,
                target,
                (&mut session, &mut memento, &mut reason)
            )
            .await,
            Ok(true)
        );
        assert_eq!(notice, matches!(case, IdleCase::Thread));
        if notice {
            assert_eq!(discord.successful_requests_for(channel.get()).len(), 1);
            crate::services::chat::http::post_message(
                &discord.http,
                channel,
                serde_json::json!({"content":"첫 답"}),
            )
            .await?;
            let sent = discord.successful_requests_for(channel.get());
            assert_eq!(sent.len(), 2);
            assert!(sent[0].contains("/resume") && sent[1].contains("첫 답"));
        }
        assert_eq!((session, resume().await), (None, None));
    }
    assert!(crate::db::session_transcripts::pending_idle(&pool, channel.get(), &key).await?);
    if matches!(case, IdleCase::Channel) {
        let saved = Setting(TERMINAL_MOVE, &raw).read(&pool).await?.unwrap();
        let saved: serde_json::Value = serde_json::from_str(&saved)?;
        assert!(saved["resume"].is_null());
        assert_eq!(saved["host"], "rex");
    }
    #[cfg(unix)]
    if matches!(case, IdleCase::Single) {
        let skipped: bool = sqlx::query_scalar("SELECT recent_context ? 'skip_restore' FROM channel_session_clear_boundaries WHERE channel_id=$1")
            .bind(channel.to_string()).fetch_one(&pool).await?;
        assert!(skipped);
    }
    let writes = discord.every_write();
    assert_eq!(
        writes.len(),
        if matches!(case, IdleCase::Thread) {
            2
        } else {
            1
        }
    );
    assert!(writes[0].starts_with("POST "));
    let body: serde_json::Value = serde_json::from_str(writes[0].splitn(3, ' ').nth(2).unwrap())?;
    assert_eq!(body["flags"], 4096);
    assert_eq!(
        body["allowed_mentions"],
        serde_json::json!({"parse":[],"replied_user":false})
    );
    assert_eq!(
        body["embeds"][0]["title"],
        crate::services::turn_summary_line::NEW_CHAT_TITLE
    );
    let text = body["embeds"][0]["description"].as_str().unwrap();
    assert!(text.contains("48시간") && text.contains("/resume"));
    use crate::db::session_transcripts::{
        PersistSessionTranscript, idle_previous, pending_idle, persist_turn_db,
        record_terminal_clear,
    };
    assert_eq!(idle_previous(&pool, row).await?.unwrap().session_id, id);
    for turn_id in ["first", "second"] {
        let turn = PersistSessionTranscript {
            turn_id,
            session_key: Some(&key),
            channel_id: Some(&raw),
            agent_id: None,
            provider: Some("claude"),
            user_message: "새 글",
            assistant_message: "새 답",
            events: &[],
            duration_ms: None,
            turn_started_at_millis: None,
        };
        assert!(persist_turn_db(Some(&pool), turn).await?);
        assert!(!pending_idle(&pool, channel.get(), &key).await?);
        assert_eq!(idle_previous(&pool, row).await?.unwrap().session_id, id);
    }
    record_terminal_clear(&pool, channel.get(), chrono::Utc::now()).await?;
    assert!(idle_previous(&pool, row).await?.is_none());
    pool.close().await;
    db.drop().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn an_old_agy_conversation_is_handed_over_and_never_resumed_pg() -> anyhow::Result<()> {
    use super::{EXPIRED, ExpiryTarget, Selection, expire_before_resume, for_channel};
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
    use crate::domain::ids::ChannelId;
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::agy_delivery::recorded_resume_selector;
    use crate::services::chat::{adk_session, make_shared_data_for_tests_with_storage};
    use crate::services::tui_input::human_frame::history::v2::transcript_evidence::MAX_IDLE;
    use std::time::{Duration, SystemTime};

    let host = crate::config::pin_runtime_host_for_test();
    let home = host.root.path().canonicalize()?;
    let _home = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &home);
    let _node = crate::config::session_hosts::force_for_test(Some("agy-fixture"), &[]);
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let provider = ProviderKind::Antigravity;
    let channel = ChannelId::new(1_090_700_006);
    let key = adk_session::build_namespaced_session_key(
        &shared.token_hash,
        &provider,
        "fixture-agy-expiry",
    );
    let owner =
        crate::services::turn_host::expected_owner(&provider, channel.get(), Some(&key)).unwrap();
    let mut record = test_support::pending(&owner, &uuid::Uuid::new_v4().to_string());
    record.state = HostedState::Retired;
    record.source_ref.initial_source = Some("fixture-relay".into());
    let [current, superseded] = [(); 2].map(|()| uuid::Uuid::new_v4().to_string());
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash,
             channel_id, cwd, raw_provider_session_id, claude_session_id, hosted_execution)
         VALUES ($1, 'antigravity', 'idle', 'discord_channel', $2, $3, $4, $5, $6, $7)",
    )
    .bind(&key)
    .bind(&shared.token_hash)
    .bind(channel.to_string())
    .bind(home.to_str())
    .bind(&current)
    .bind(&superseded)
    .bind(test_support::wire(&record))
    .execute(&pool)
    .await?;
    let path = agy_transcript(&home, &current);
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(&path, "{}\n")?;
    let selection = Selection {
        key: Some(&key),
        ..Default::default()
    };
    let previous = for_channel(&shared, &provider, channel, selection)
        .await
        .map_err(anyhow::Error::msg)?
        .unwrap();
    assert_eq!(
        (previous.session_id, previous.path),
        (current.clone(), Some(path.clone()))
    );
    let root = std::path::PathBuf::from(&owner.runtime_root);
    let resumes = || {
        let (scope, row) = (
            (root.as_path(), shared.token_hash.as_str()),
            (channel.get(), Some(key.as_str())),
        );
        recorded_resume_selector(&pool, &provider, scope, row)
    };
    let transition = shared
        .session_transition_locks
        .acquire(channel)
        .await
        .unwrap();
    let rebound = uuid::Uuid::new_v4().to_string();
    let old = MAX_IDLE + Duration::from_secs(3600);
    let mut seen = Vec::new();
    let select = "UPDATE sessions SET raw_provider_session_id = $2 WHERE session_key = $1";
    let unidentify = "UPDATE sessions SET raw_provider_session_id = $2, identity_kind = NULL,
         channel_id = NULL, discord_token_hash = NULL, hosted_execution = NULL
         WHERE session_key = $1";
    for (age, before) in [
        (MAX_IDLE / 4, select),
        (old, select),
        (old, select),
        (old, unidentify),
    ] {
        std::fs::File::open(&path)?.set_modified(SystemTime::now() - age)?;
        sqlx::query(before)
            .bind(&key)
            .bind(&current)
            .execute(&pool)
            .await?;
        let mut rebind = pool.begin().await?;
        let racing = seen.len() == 2;
        if racing {
            sqlx::query(select)
                .bind(&key)
                .bind(&rebound)
                .execute(&mut *rebind)
                .await?;
        }
        let (mut session, mut memento, mut reason) = (Some(superseded.clone()), true, "resume");
        let mut notice = false;
        let expire = expire_before_resume(
            &shared,
            &provider,
            channel,
            ExpiryTarget {
                cutoff: None,
                notice: &mut notice,
                mode: crate::services::turn_host::ExecutionMode::NonTerminal,
                cwd: home.to_str().unwrap(),
                key: Some(&key),
                logical: None,
                transition: &transition,
                current: None,
            },
            (&mut session, &mut memento, &mut reason),
        );
        let rebind_while_clearing = async {
            while racing
                && !sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM pg_stat_activity
                     WHERE datname = current_database() AND wait_event_type = 'Lock')",
                )
                .fetch_one(&pool)
                .await?
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            rebind.commit().await
        };
        let (expired, rebind) = tokio::join!(
            expire,
            tokio::time::timeout(Duration::from_secs(20), rebind_while_clearing)
        );
        rebind??;
        assert_eq!(reason == EXPIRED && session.is_none(), expired == Ok(true));
        seen.push((expired, resumes().await));
    }
    assert_eq!(
        seen,
        [
            (Ok(false), Some(current)),
            (Ok(true), None),
            (Err("expired_hosted_row_changed"), Some(rebound)),
            (Ok(true), None),
        ]
    );
    pool.close().await;
    db.drop().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn expiry_hands_the_ended_session_to_the_next_first_prompt_pg() -> anyhow::Result<()> {
    use super::{ExpiryTarget, expire_before_resume};
    use crate::db::session_transcripts::{PersistSessionTranscript, persist_turn_db};
    use crate::domain::ids::ChannelId;
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::prompt::{DispatchProfile, load_channel_recent_context};
    use crate::services::chat::{adk_session, make_shared_data_for_tests_with_storage};
    use std::time::{Duration, SystemTime};

    let homes = crate::config::pin_runtime_host_for_test();
    let cwd = homes.root.path().canonicalize()?;
    let _home = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &cwd);
    let codex_home = std::path::PathBuf::from(std::env::var_os("CODEX_HOME").unwrap());
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let mut number = 9_845_200;
    for provider in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
    ] {
        for present in [true, false] {
            number += 1;
            let channel = ChannelId::new(number);
            let channel_text = channel.to_string();
            let id = uuid::Uuid::new_v4().to_string();
            let path = match provider {
                ProviderKind::Claude => {
                    crate::services::claude_tui::transcript_tail::claude_transcript_path_candidates(
                        &cwd,
                        &id,
                        Some(homes.claude_home.path()),
                    )
                    .unwrap()
                    .into_iter()
                    .next()
                    .unwrap()
                }
                ProviderKind::Antigravity => agy_transcript(&cwd, &id),
                _ => codex_home
                    .join("sessions")
                    .join(format!("rollout-2026-01-01T00-00-00-{id}.jsonl")),
            };
            std::fs::create_dir_all(path.parent().unwrap())?;
            let meta = serde_json::json!({"type":"session_meta","payload":{"id":id,"cwd":cwd}});
            std::fs::write(&path, format!("{meta}\n"))?;
            std::fs::File::open(&path)?
                .set_modified(SystemTime::now() - Duration::from_secs(49 * 3600))?;
            let path = path.canonicalize()?;
            let turn = |turn_id, question, started| PersistSessionTranscript {
                turn_id,
                session_key: None,
                channel_id: Some(&channel_text),
                agent_id: None,
                provider: Some(provider.as_str()),
                user_message: question,
                assistant_message: "stored answer",
                events: &[],
                duration_ms: None,
                turn_started_at_millis: started,
            };
            let (before, after) = (format!("before-{number}"), format!("after-{number}"));
            assert!(persist_turn_db(Some(&pool), turn(&before, "earlier question", None)).await?);
            let started = chrono::Utc::now().timestamp_millis();
            let logical = format!("fixture-severed-{number}");
            let key =
                adk_session::build_namespaced_session_key(&shared.token_hash, &provider, &logical);
            let transition = shared
                .session_transition_locks
                .acquire(channel)
                .await
                .unwrap();
            let (mut session, mut memento, mut reason) = (Some(id.clone()), true, "resume");
            #[cfg(unix)]
            if provider != ProviderKind::Antigravity {
                use crate::services::chat::runtime_store::channel_prefs::{
                    TerminalMove, begin_terminal_move,
                };
                use crate::services::session_host::{HostKind, thread_host};
                let note = TerminalMove {
                    provider: String::new(),
                    was_screen: false,
                    host: "rex".into(),
                    resume: Some(crate::domain::host_observation::EffortResume {
                        original: None,
                        native_session: id.clone(),
                        operation: "terminal-switch".into(),
                        retired_nonce: "expired".into(),
                        required: true,
                    }),
                    mode: None,
                };
                begin_terminal_move(&pool, number, &note).await.unwrap();
                thread_host::begin_switch(number, HostKind::Rex, note.resume);
            }
            let mut notice = false;
            let expired = expire_before_resume(
                &shared,
                &provider,
                channel,
                ExpiryTarget {
                    cutoff: None,
                    notice: &mut notice,
                    mode: crate::services::turn_host::ExecutionMode::NonTerminal,
                    cwd: cwd.to_str().unwrap(),
                    key: Some(&key),
                    logical: (provider != ProviderKind::Antigravity).then_some(logical.as_str()),
                    transition: &transition,
                    current: None,
                },
                (&mut session, &mut memento, &mut reason),
            )
            .await;
            assert_eq!(expired, Ok(true), "{provider:?}");
            assert!(!notice);
            #[cfg(unix)]
            if provider != ProviderKind::Antigravity {
                use crate::services::session_host::thread_host;
                let notes =
                    crate::services::chat::runtime_store::channel_prefs::terminal_moves(&pool)
                        .await
                        .unwrap();
                let (_, note) = notes.into_iter().find(|(at, _)| *at == number).unwrap();
                let note = note.unwrap();
                assert_eq!(note.host, "rex");
                assert!(note.resume.is_none());
                thread_host::end_switch(number, false);
            }
            if !present {
                std::fs::remove_file(&path)?;
            }
            let load = || {
                load_channel_recent_context(
                    Some(&pool),
                    channel,
                    None,
                    true,
                    false,
                    false,
                    DispatchProfile::Full,
                    false,
                )
            };
            let first = load().await.unwrap();
            assert_eq!(
                first.audit_reason,
                "context_severed;pairs=1;previous_session=true"
            );
            assert!(first.rendered_context.contains("earlier question"));
            assert!(first.rendered_context.contains(&id));
            assert_eq!(
                first.rendered_context.contains(path.to_str().unwrap()),
                present,
                "{provider:?}"
            );
            assert!(
                persist_turn_db(
                    Some(&pool),
                    turn(&after, "expiring question", Some(started))
                )
                .await?,
                "the turn that found the expiry stays in its channel's history"
            );
            let next = load().await.unwrap();
            assert_eq!(next.pair_count, 2, "{provider:?}");
            assert!(!next.rendered_context.contains(&id));
        }
    }
    pool.close().await;
    db.drop().await;
    Ok(())
}

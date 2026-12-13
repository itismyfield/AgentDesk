//! Restart recovery delivering a scheduled snapshot answer through each direct body path.

use crate::services::discord::host_teardown_fixture_test_host::shared_on;
use crate::services::discord::host_teardown_gate::test_support::{Stored, channel_key, seed};
use crate::services::discord::inflight;
use crate::services::discord::outbound::restart_report_types::RestartReportContext;
use crate::services::discord::recovery_engine::o_cut_recorder;
use crate::services::discord::recovery_engine::restore_inflight::restore_inflight_turns;
use crate::services::discord::restart_report;
use crate::services::discord::scheduled_turn::{SKIP_FALLBACK_SETTLE_IN_TASK, ScheduledTurnMark};
use crate::services::provider::ProviderKind;
use crate::services::scheduled_messages::turn_completion::tests::{
    delivery_state, launch_agent_delivery,
};
use crate::services::session_host::test_support::{InjectedLivenessGuard, InjectedPresenceGuard};
use crate::services::session_host::{HostLiveness, HostPresence, HostSessionRef};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BodyPath {
    /// A restart report and a success result written while the process was down.
    CompletedDuringDowntime,
    /// A captured, never-sent `full_response` with a drained success result.
    CapturedFullResponse,
    /// No captured text: the answer comes from the output's success result.
    OutputTerminalSuccess,
}

/// Each direct body path records before its visible completion drops the row, so the poll
/// settles it with no late record; the isolated answer writes no channel transcript.
#[tokio::test]
async fn each_direct_body_restore_records_before_its_visible_completion_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = shared_on(&pool).await;
    let provider = ProviderKind::Claude;
    let transcripts = tempfile::tempdir().unwrap();
    let mut probes = Vec::new();
    let mut cases = Vec::new();
    for (n, path) in [
        BodyPath::CompletedDuringDowntime,
        BodyPath::CapturedFullResponse,
        BodyPath::OutputTerminalSuccess,
    ]
    .into_iter()
    .enumerate()
    {
        let channel = 1_479_742_100_000_000_000 + n as u64;
        let name = provider.build_tmux_session_name(&format!("i7420-body-{n}"));
        seed(
            &pool,
            &channel_key(&shared, &name),
            &name,
            channel,
            Stored::Legacy,
        )
        .await;
        let session = HostSessionRef::tmux(&name);
        probes.push((
            InjectedLivenessGuard::set(session, HostLiveness::DeadOrAbsent),
            InjectedPresenceGuard::set(session, HostPresence::Missing),
        ));
        let turn = format!("i7420-body-turn-{n}");
        launch_agent_delivery(&pool, &format!("i7420-body-{n}"), &turn, true, "fail").await;
        let body = format!("I7420 scheduled snapshot answer via {path:?}");
        let output = transcripts.path().join(format!("{n}.jsonl"));
        let assistant = serde_json::json!({"type": "assistant", "message": {"role": "assistant",
            "content": [{"type": "text", "text": body}]}});
        let result = serde_json::json!({"type": "result", "subtype": "success", "result": body});
        std::fs::write(&output, format!("{assistant}\n{result}\n")).unwrap();
        let mut state = inflight::InflightTurnState::new(
            provider.clone(),
            channel,
            None,
            7,
            channel + 1,
            channel + 2,
            "scheduled prompt".into(),
            Some("snapshot-provider-session".into()),
            Some(name),
            Some(output.display().to_string()),
            None,
            0,
        );
        state.born_generation = 0;
        state.turn_start_offset = Some(0);
        state.scheduled = ScheduledTurnMark::Scheduled {
            turn_id: turn.clone(),
            isolated: true,
            outcome: None,
        };
        if path == BodyPath::CapturedFullResponse {
            state.full_response = body.clone();
        }
        if path == BodyPath::CompletedDuringDowntime {
            let context = RestartReportContext::from_bridge(provider.clone(), channel, None, None);
            restart_report::announce_restart(&context).expect("restart report");
        }
        inflight::save_inflight_state_create_new(&state).unwrap();
        cases.push((path, channel, turn, body));
    }
    let discord = o_cut_recorder::start(cases[0].1).await;

    SKIP_FALLBACK_SETTLE_IN_TASK
        .scope(
            (),
            restore_inflight_turns(&discord.http, &shared, &provider),
        )
        .await;

    let shown = discord.contents();
    for (path, channel, turn, body) in &cases {
        assert!(
            shown.iter().any(|content| content.contains(body.as_str())),
            "{path:?} relayed its answer: {shown:?}"
        );
        assert!(
            inflight::load_inflight_state(&provider, *channel).is_none(),
            "{path:?} completed and dropped its row"
        );
        assert_eq!(
            delivery_state(&pool, turn).await,
            ("running".to_string(), Some("delivered".to_string())),
            "{path:?} recorded before the visible completion"
        );
    }
    let transcripts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM session_transcripts")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        transcripts, 0,
        "an isolated answer writes no channel transcript"
    );
    drop(probes);
    pool.close().await;
    db.drop().await;
}

/// A recovered turn that ended with no answer text ends empty: its receipt names the origin
/// under the execution id before the restore drops the row, so no later pass records failed.
#[tokio::test]
async fn an_answerless_recovered_turn_records_empty_before_its_row_goes_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared = shared_on(&pool).await;
    let provider = ProviderKind::Claude;
    let transcripts = tempfile::tempdir().unwrap();
    let mut probes = Vec::new();
    let mut cases = Vec::new();
    for (n, path) in [
        BodyPath::CompletedDuringDowntime,
        BodyPath::OutputTerminalSuccess,
    ]
    .into_iter()
    .enumerate()
    {
        let channel = 1_479_742_100_000_000_010 + n as u64;
        let name = provider.build_tmux_session_name(&format!("i7340-empty-{n}"));
        seed(
            &pool,
            &channel_key(&shared, &name),
            &name,
            channel,
            Stored::Legacy,
        )
        .await;
        let session = HostSessionRef::tmux(&name);
        probes.push((
            InjectedLivenessGuard::set(session, HostLiveness::DeadOrAbsent),
            InjectedPresenceGuard::set(session, HostPresence::Missing),
        ));
        let output = transcripts.path().join(format!("{n}.jsonl"));
        let result = serde_json::json!({"type": "result", "subtype": "success", "result": ""});
        std::fs::write(&output, format!("{result}\n")).unwrap();
        let mut state = inflight::InflightTurnState::new(
            provider.clone(),
            channel,
            None,
            7,
            channel + 1,
            channel + 2,
            "prompt".into(),
            Some("empty-provider-session".into()),
            Some(name),
            Some(output.display().to_string()),
            None,
            0,
        );
        state.born_generation = 0;
        state.turn_start_offset = Some(0);
        state.input_origin_ids = vec![format!("G-empty-{n}")];
        if path == BodyPath::CompletedDuringDowntime {
            let context = RestartReportContext::from_bridge(provider.clone(), channel, None, None);
            restart_report::announce_restart(&context).expect("restart report");
        }
        inflight::save_inflight_state_create_new(&state).unwrap();
        cases.push((path, state));
    }
    let discord = o_cut_recorder::start(cases[0].1.channel_id).await;

    restore_inflight_turns(&discord.http, &shared, &provider).await;

    for (path, state) in &cases {
        assert!(
            inflight::load_inflight_state(&provider, state.channel_id).is_none(),
            "{path:?} dropped its row"
        );
        let receipt: Option<(Vec<String>, String)> = sqlx::query_as(
            "SELECT consumed_origin_ids, terminal_outcome FROM turns
             WHERE turn_id = $1 AND terminal_outcome IS NOT NULL",
        )
        .bind(format!(
            "discord:{}:{}",
            state.channel_id, state.user_msg_id
        ))
        .fetch_optional(&pool)
        .await
        .unwrap();
        let empty = (state.input_origin_ids.clone(), "empty".to_string());
        assert_eq!(receipt, Some(empty), "{path:?}");
    }
    drop(probes);
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
async fn restore_without_send_permission(
    shared: &std::sync::Arc<crate::services::discord::SharedData>,
    provider: &ProviderKind,
) -> usize {
    use axum::http::{Method, StatusCode};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let writes = Arc::new(AtomicUsize::new(0));
    let count = writes.clone();
    let app = axum::Router::new().fallback(move |method: Method| {
        if method == Method::POST || method == Method::PATCH {
            count.fetch_add(1, Ordering::SeqCst);
        }
        async {
            (
                StatusCode::FORBIDDEN,
                axum::Json(serde_json::json!({"message":"Missing Permissions","code":50013})),
            )
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http = Arc::new(
        poise::serenity_prelude::HttpBuilder::new("sibling")
            .proxy(format!("http://{}", listener.local_addr().unwrap()))
            .ratelimiter_disabled(true)
            .build(),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    restore_inflight_turns(&http, shared, provider).await;
    server.abort();
    writes.load(Ordering::SeqCst)
}

#[cfg(unix)]
#[tokio::test]
async fn downtime_tui_interrupts_without_reposting_and_hands_off_the_original_once_pg() {
    use crate::domain::lifecycle::InflightRestartMode;
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
    use crate::services::discord::outbound::completed_turn_ledger::settled_user_msg_ids;
    use crate::services::discord::queue_io::cancel_backstop_test_support::{
        owner_wakes, set_owner_wake_for_tests,
    };
    use crate::services::discord::queue_io::input_owner::{
        admission::{Admission, AdmissionTicket, admit},
        drive::{self, Drive},
        effect::{Completion, PreparedPayload},
        pump,
    };
    use crate::services::discord::recovery_engine::interrupted_recovery_message_for_test;
    use crate::services::discord::{runtime_bootstrap, runtime_store};
    use crate::services::turn_orchestrator::ChannelMailboxRegistry;
    use crate::test_support::wait::{WAIT_CAP, poll_within};
    use poise::serenity_prelude::ChannelId;
    use runtime_store::allocate_and_publish_process_generation_for_tests as next_boot;
    use serde_json::json;
    use std::sync::Arc;

    let env = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let mut violations = Vec::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let transcripts = tempfile::tempdir().unwrap();
    for (case, (provider, kind, result, published)) in [
        (ProviderKind::Claude, ClaudeTui, "cancelled", false),
        (ProviderKind::Claude, ClaudeTui, "old wrapper answer", false),
        (ProviderKind::Codex, CodexTui, "", false),
        (ProviderKind::Claude, ClaudeTui, "already delivered", true),
    ]
    .into_iter()
    .enumerate()
    {
        let root_dir = tempfile::tempdir_in(env.path()).unwrap();
        let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root_dir.path(),
        );
        let cancelled = case == 0;
        let _birth = next_boot(true);
        let mut shared = shared_on(&pool).await;
        shared.settings.write().await.provider = provider.clone();
        let id = 1_479_765_100_000_000_100 + case as u64;
        let channel = ChannelId::new(id);
        let name = provider.build_tmux_session_name(&format!("downtime-{id}"));
        let key = crate::services::discord::adk_session::build_namespaced_session_key(
            &shared.token_hash,
            &provider,
            &name,
        );
        seed(&pool, &key, &name, id, Stored::Legacy).await;
        let session = HostSessionRef::tmux(&name);
        let _dead = InjectedLivenessGuard::set(session, HostLiveness::DeadOrAbsent);
        let _missing = InjectedPresenceGuard::set(session, HostPresence::Missing);
        let output = transcripts.path().join(format!("{id}.jsonl"));
        let terminal = json!({"type":"result","subtype":"success","result":result});
        std::fs::write(&output, format!("{terminal}\n")).unwrap();
        let mut row = inflight::InflightTurnState::new(
            provider.clone(),
            id,
            None,
            7,
            id + 10,
            0,
            "prompt".into(),
            None,
            Some(name),
            Some(output.display().to_string()),
            None,
            0,
        );
        if provider == ProviderKind::Claude {
            let did = format!("work-{id}");
            let mut config = crate::config::Config::default();
            config.policies.dir = transcripts.path().to_owned();
            config.policies.hot_reload = false;
            Arc::get_mut(&mut shared).unwrap().policy.engine = Some(
                crate::engine::PolicyEngine::new_with_pg(
                    &config,
                    Some(pool.clone()),
                    crate::services::discord::health::slot_row_host_refusal,
                )
                .unwrap(),
            );
            sqlx::query("INSERT INTO task_dispatches (id, status, dispatch_type, thread_id) VALUES ($1, 'pending', 'implementation', $2)")
                .bind(&did).bind(id.to_string()).execute(&pool).await.unwrap();
            row.user_text = format!("DISPATCH:{did} - prompt");
            row.thread_id = Some(id);
            row.dispatch_id = Some(did);
        }
        row.runtime_kind = Some(kind);
        row.channel_name = Some(
            if provider == ProviderKind::Claude {
                "adk-cc"
            } else {
                "adk-cdx"
            }
            .into(),
        );
        let turn_id = format!("discord:{id}:{}", row.user_msg_id);
        if published {
            use crate::db::session_transcripts::{PersistSessionTranscript, persist_turn_db};
            assert!(
                persist_turn_db(
                    Some(&pool),
                    PersistSessionTranscript {
                        turn_id: &turn_id,
                        channel_id: Some(&id.to_string()),
                        provider: Some(provider.as_str()),
                        dispatch_id: row.dispatch_id.as_deref(),
                        user_message: &row.user_text,
                        assistant_message: result,
                        session_key: Some("published-session"),
                        agent_id: None,
                        duration_ms: Some(77),
                        events: &[],
                        turn_started_at_millis: None,
                    }
                )
                .await
                .unwrap()
            );
        }
        row.full_response = "old captured answer".into();
        row.input_origin_ids = vec![format!("origin-{id}")];
        inflight::save_inflight_state_create_new(&row).unwrap();
        let context = RestartReportContext::from_bridge(provider.clone(), id, None, None);
        let attempt = uuid::Uuid::new_v4().to_string();
        let root = runtime_store::agentdesk_root().unwrap();
        let ack = root.join(format!("restart_persisted.{attempt}"));
        let commit = runtime_bootstrap::commit_restart_for_tests;
        if cancelled {
            let fault = runtime_store::rename_fault::Armed::new(&ack);
            assert!(commit(&shared, &context, attempt.clone()).await.is_err());
            let (renames, errors) = fault.evidence();
            assert_eq!((renames, errors.len()), (1, 1));
            assert_eq!(
                inflight::load_inflight_state_read_only(&provider, id)
                    .unwrap()
                    .restart_attempt
                    .as_ref(),
                Some(&attempt)
            );
            assert!(
                std::process::Command::new("bash")
                    .args([
                        "-c",
                        r#"source "$1" && clear_restart_drain_mode "$2" "$3""#,
                        "cancel"
                    ])
                    .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/_defaults.sh"))
                    .arg(&root)
                    .arg(&attempt)
                    .env("BASH_ENV", "/dev/null")
                    .status()
                    .unwrap()
                    .success()
            );
            assert!(root.join(format!("restart_cancelled.{attempt}")).is_file());
            let beta = RestartReportContext::from_bridge(provider.clone(), id + 100, None, None);
            commit(&shared, &beta, uuid::Uuid::new_v4().to_string())
                .await
                .unwrap();
            assert!(!ack.exists());
        } else {
            commit(&shared, &context, attempt.clone()).await.unwrap();
        }

        let report_path = runtime_store::discord_restart_reports_root()
            .unwrap()
            .join(provider.as_str())
            .join(format!("{id}.{attempt}.json"));
        assert!(report_path.is_file());
        let _restart = next_boot(true);
        Arc::get_mut(&mut shared)
            .unwrap()
            .restart
            .current_generation = runtime_store::process_generation();

        let next = id + 20;
        let persistence = crate::services::discord::queue_dispatch::persistence_context(
            &shared, &provider, channel,
        );
        {
            let before = ChannelMailboxRegistry::default();
            let owner = before.handle(channel);
            owner
                .v2_ensure_channel(&persistence, channel)
                .await
                .unwrap();
            let original = serde_json::from_value(json!({
                "author_id":7, "message_id":next, "channel_id":id, "source_message_ids":[next],
                "queued_generation":row.born_generation, "text":"waiting original"
            }))
            .unwrap();
            assert!(matches!(
                admit(&owner, &original, AdmissionTicket::new()).await,
                Admission::Accepted(_)
            ));
        }
        let mailbox = shared.mailbox(channel);
        assert!(
            mailbox
                .v2_adopt_kept_file(&persistence, channel)
                .await
                .unwrap()
        );
        let (sent, mut submissions) = tokio::sync::mpsc::unbounded_channel::<(u64, String)>();
        let target = provider.as_str().to_owned();
        let drive = Arc::new(Drive {
            channel: id,
            mailbox: mailbox.clone(),
            notice: None,
            settled: None,
            handoff: Arc::new(move |front| {
                let (mailbox, sent, target) = (mailbox.clone(), sent.clone(), target.clone());
                Box::pin(async move {
                    let message = front.1.message_id;
                    let claim = drive::claim_turn(&mailbox, message, &front)
                        .await?
                        .expect("queue front");
                    let payload = PreparedPayload {
                        frame: front.1.text,
                        sources: vec![],
                        attempt: json!({"nonce":"next","provider":target,
                            "target":{"host":"tmux","owner":"next","root":"/fixture","execution_nonce":"next"},
                            "source":{"kind":"pre_source","expected_session_id":null,
                                "expected_transcript":null,"binding_watermark":null}}),
                    };
                    let leaf = Box::new(move |frame| {
                        sent.send((message, frame)).unwrap();
                        Ok(Completion::Submitted)
                    });
                    pump::submit_front(&mailbox, Some(claim), payload, Arc::new(|| 10_000), leaf)
                        .await?;
                    Ok(())
                })
            }),
        });
        let wake = drive.clone();
        let previous =
            set_owner_wake_for_tests(channel, Some(Arc::new(move || drive::wake(wake.clone()))));
        let discord = o_cut_recorder::start(id).await;
        let dispatch_state = async |did: &str| {
            sqlx::query_as::<_, (String, i64)>(
                "SELECT status, (SELECT count(*) FROM dispatch_outbox WHERE dispatch_id = $1 AND action = 'followup') FROM task_dispatches WHERE id = $1",
            ).bind(did).fetch_one(&pool).await.unwrap()
        };
        if !published {
            let mut sibling = shared_on(&pool).await;
            Arc::get_mut(&mut sibling).unwrap().token_hash = "sibling".to_owned();
            {
                let mut settings = sibling.settings.write().await;
                settings.provider = provider.clone();
                settings.allowed_channel_ids = vec![id + 1];
            }
            let denied = provider == ProviderKind::Codex;
            let posts = if denied {
                restore_without_send_permission(&sibling, &provider).await
            } else {
                let bot = if cancelled { &shared } else { &sibling };
                restore_inflight_turns(&discord.http, bot, &provider).await;
                discord.contents().len()
            };
            let reserved = crate::config::runtime_root()
                .unwrap()
                .join("o_restart_notices")
                .join(id.to_string())
                .exists();
            let receipt = sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM turns WHERE turn_id=$1 AND terminal_outcome IS NOT NULL)")
                .bind(&turn_id).fetch_one(&pool).await.unwrap();
            let dispatched = if let Some(did) = row.dispatch_id.as_deref() {
                dispatch_state(did).await != ("pending".into(), 0)
                    || sqlx::query_scalar::<_, bool>(
                        "SELECT EXISTS(SELECT FROM session_transcripts WHERE dispatch_id=$1)",
                    )
                    .bind(did)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            } else {
                false
            };
            let cleared = inflight::load_inflight_state_read_only(&provider, id).is_none();
            let wakes = owner_wakes(channel);
            let effects = (posts, reserved, receipt, dispatched, cleared, wakes);
            if effects != (0, false, false, false, false, 0)
                || !submissions.is_empty()
                || !report_path.is_file()
            {
                eprintln!(
                    "cancelled={cancelled} denied={denied} (POST, reserved, receipt, dispatch, clear, wake)={effects:?}"
                );
                violations.push((cancelled, denied, effects));
                set_owner_wake_for_tests(channel, previous);
                continue;
            }
            assert!(drive.mailbox.v2_holds_source(next).await.unwrap());
            if cancelled {
                set_owner_wake_for_tests(channel, previous);
                continue;
            }
        }
        if provider == ProviderKind::Codex {
            let blocked = crate::config::runtime_root()
                .unwrap()
                .join("o_restart_notices")
                .join(id.to_string());
            std::fs::create_dir_all(blocked.parent().unwrap()).unwrap();
            std::fs::write(&blocked, b"fault").unwrap();
            restore_inflight_turns(&discord.http, &shared, &provider).await;
            assert!(discord.contents().is_empty() && submissions.is_empty());
            assert!(
                inflight::load_inflight_state_read_only(&provider, id).is_some()
                    && report_path.exists()
            );
            assert!(!sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM turns WHERE turn_id=$1 AND terminal_outcome IS NOT NULL)")
                .bind(&turn_id).fetch_one(&pool).await.unwrap());
            std::fs::remove_file(blocked).unwrap();
        }
        if let Some(did) = row.dispatch_id.as_deref() {
            sqlx::query("ALTER TABLE task_dispatches ADD CONSTRAINT reject_completion CHECK (status <> 'completed') NOT VALID")
                .execute(&pool).await.unwrap();
            restore_inflight_turns(&discord.http, &shared, &provider).await;
            assert_eq!(dispatch_state(did).await, ("pending".into(), 0));
            let evidence: (String, bool) = sqlx::query_as(
                "SELECT assistant_message, channel_context FROM session_transcripts WHERE dispatch_id = $1",
            ).bind(did).fetch_one(&pool).await.unwrap();
            assert_eq!(evidence, (result.to_owned(), published));
            if published {
                let duration: i64 = sqlx::query_scalar(
                    "SELECT duration_ms::bigint FROM session_transcripts WHERE turn_id=$1",
                )
                .bind(&turn_id)
                .fetch_one(&pool)
                .await
                .unwrap();
                assert_eq!(duration, 77);
            }
            let retained = inflight::load_inflight_state_read_only(&provider, id).unwrap();
            assert_eq!(retained.restart_attempt.as_deref(), Some(attempt.as_str()));
            assert!(report_path.exists());
            let receipt: (Vec<String>, String) = sqlx::query_as(
                "SELECT consumed_origin_ids,terminal_outcome FROM turns WHERE turn_id=$1",
            )
            .bind(&turn_id)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(receipt, (row.input_origin_ids.clone(), "failed".into()));
            if !published {
                let gateway = o_cut_recorder::start(id).await;
                restart_report::flush_restart_reports(&gateway.http, &shared, &provider).await;
                assert_eq!(gateway.contents().len(), 1);
                assert!(!report_path.exists());
                let proof = std::fs::read(&ack).unwrap();
                commit(&shared, &context, uuid::Uuid::new_v4().to_string())
                    .await
                    .unwrap();
                let carried = inflight::load_inflight_state_read_only(&provider, id).unwrap();
                assert_eq!(carried.restart_generation, retained.restart_generation);
                assert_eq!(carried.restart_attempt, retained.restart_attempt);
                assert_eq!(std::fs::read(&ack).unwrap(), proof);
            }
            assert!(submissions.is_empty());
            sqlx::query("ALTER TABLE task_dispatches DROP CONSTRAINT reject_completion")
                .execute(&pool)
                .await
                .unwrap();
        }
        let _retry = next_boot(true);
        let resumed = inflight::load_channel_inflight_for_probe(&provider, id)
            .unwrap()
            .expect("unsettled restart must survive the next boot");
        assert_eq!(
            resumed.restart_mode,
            Some(InflightRestartMode::DrainRestart)
        );
        assert_eq!(resumed.restart_attempt.as_deref(), Some(attempt.as_str()));
        let marker = interrupted_recovery_message_for_test(&resumed, "");
        restore_inflight_turns(&discord.http, &shared, &provider).await;
        if let Some(did) = row.dispatch_id.as_deref() {
            assert_eq!(dispatch_state(did).await, ("completed".into(), 1));
        }
        let observed = poll_within(
            async || {
                let writes: Vec<_> = discord
                    .calls()
                    .into_iter()
                    .filter(|call| {
                        call.route.starts_with("POST ") || call.route.starts_with("PATCH ")
                    })
                    .collect();
                let unexpected = writes
                    .iter()
                    .any(|call| call.content.as_ref() != Some(&marker));
                let handed_off = !submissions.is_empty() && !drive::running_for_test(id);
                (unexpected || (!writes.is_empty() && handed_off))
                    .then_some(writes)
                    .ok_or_else(|| format!("waiting for notice and handoff on {id}"))
            },
            WAIT_CAP,
            "downtime restore",
        )
        .await;
        set_owner_wake_for_tests(channel, previous);
        assert_eq!(owner_wakes(channel), 1);
        let writes = observed.unwrap();
        assert_eq!(writes.len(), 1, "{writes:?}");
        let notice = &writes[0];
        assert_eq!(notice.content.as_ref(), Some(&marker), "legacy body POST");
        assert!(
            notice.route.starts_with("POST ")
                && notice.route.ends_with(&format!("/channels/{id}/messages")),
            "{notice:?}"
        );
        assert_eq!(
            submissions.try_recv().unwrap(),
            (next, "waiting original".to_owned())
        );
        assert!(submissions.try_recv().is_err());
        let queue = drive
            .mailbox
            .v2_request(|slot| slot.as_ref().unwrap().json())
            .await
            .unwrap();
        assert_eq!(queue["items"], json!([]));
        assert!(queue["head_injection"].is_null());
        assert!(!settled_user_msg_ids(&provider, id).contains(&row.user_msg_id));
        assert!(inflight::load_inflight_state_read_only(&provider, id).is_none());
        assert!(!report_path.exists());
        let receipt: (Vec<String>, String) = sqlx::query_as(
            "SELECT consumed_origin_ids, terminal_outcome FROM turns WHERE turn_id = $1",
        )
        .bind(format!("discord:{id}:{}", row.user_msg_id))
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(receipt, (row.input_origin_ids, "failed".into()));
    }
    pool.close().await;
    db.drop().await;
    assert!(
        violations.is_empty(),
        "cancelled, denied, (POST, reserved, receipt, dispatch, clear, wake): {violations:?}"
    );
}

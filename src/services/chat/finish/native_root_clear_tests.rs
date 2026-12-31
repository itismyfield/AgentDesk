use super::*;
use crate::config::TestRuntimeRootGuard;
use crate::services::chat::finish::native_effects::capture_evidence;
use crate::services::chat::outbound::channel::turn_io;
use crate::services::tui_input::human_frame::history::v2::native::Disposition;

const T2_CHANNEL: u64 = 1_430_000_000_008_691_000;

pub(super) fn queued_t2_clear_children(path: &str, variants: std::ops::Range<u64>) {
    use crate::services::chat::krx_session_host_test_host::hosted_termination_rig as hosted;
    let mut failures = Vec::new();
    for variant in variants {
        let home = tempfile::tempdir().unwrap();
        let output = hosted::child_command(path, T2_CHANNEL + variant, home.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !output.status.success()
            || !stdout.lines().any(|line| {
                line.starts_with("test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; ")
            })
        {
            failures.push(format!(
                "T2 variant={variant}: {}\n{stdout}\n{stderr}",
                output.status
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

pub(super) fn queued_t2_clear_child() -> bool {
    use crate::services::chat::krx_session_host_test_host::hosted_termination_rig as hosted;
    use crate::services::tui_o::cutover::test_override::CHANNELS_ENV;

    if !hosted::is_child() {
        return false;
    }
    let channels: serde_json::Value =
        serde_json::from_str(&std::env::var(CHANNELS_ENV).unwrap()).unwrap();
    let channel = channels[0][0].as_u64().unwrap();
    assert!((T2_CHANNEL..T2_CHANNEL + 19).contains(&channel));
    let rig = hosted::P11TerminationRig::boot(channel);
    let install = rig.thread_installer();
    install();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(3)
        .enable_all()
        .on_thread_start(install)
        .build()
        .unwrap()
        .block_on(async {
            if channel >= T2_CHANNEL + 17 {
                queued_t2_clear(&rig, channel, false, true).await;
            } else if channel >= T2_CHANNEL + 2 {
                restarted_unresolved_clear(&rig, channel).await;
            } else {
                queued_t2_clear(&rig, channel, channel == T2_CHANNEL + 1, false).await;
            }
        });
    true
}

async fn restarted_unresolved_clear(
    rig: &crate::services::chat::krx_session_host_test_host::hosted_termination_rig::P11TerminationRig,
    channel: u64,
) {
    use crate::services::chat::{
        actions::clear_channel_session_state, host_teardown_gate::test_support::channel_key,
        krx_session_host_test_host::hosted_termination_rig as hosted,
    };
    use crate::services::turn_orchestrator::{persisted_holds_input, v2_held_sources};
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};

    let fixture = CompletionFixture::in_runtime(TestRuntimeRootGuard::with_isolated_config()).await;
    std::fs::create_dir_all(&fixture.root).unwrap();
    let runtime = fixture._runtime.path().canonicalize().unwrap();
    let shared = r3_boot(&runtime, &fixture.singleton, &fixture.pool, 1);
    let readiness = crate::services::tui_o::writer::host::process_readiness();
    let _hosted = readiness.claim_for_test(channel);
    let logical = "AgentDesk-claude-restarted-clear";
    let locator = channel_key(&shared, logical);
    let variant = channel - T2_CHANNEL;
    let executed = matches!(variant, 7 | 8);
    let idle_primary = matches!(variant, 4 | 7..=9);
    let unverified_host = matches!(variant, 10..=12);
    let _switches = if matches!(variant, 10 | 11) {
        rig.bind_legacy(&fixture.pool, &shared.token_hash, &locator)
            .await
    } else {
        rig.bind(
            &fixture.pool,
            &shared.token_hash,
            &locator,
            if idle_primary || matches!(variant, 6 | 12) {
                hosted::HostedState::Retired
            } else {
                hosted::HostedState::Bound
            },
        )
        .await
    };
    let pane = rig
        .record(&shared.token_hash, &locator)
        .location
        .unwrap()
        .pane_id;
    sqlx::query(
        "UPDATE sessions SET claude_session_id = 'native', raw_provider_session_id = 'native',
         claude_session_id_recorded_at = NOW() WHERE session_key = $1",
    )
    .bind(&locator)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let make_source = |name: &str| {
        let transcript = fixture.root.join(name);
        std::fs::write(&transcript, "").unwrap();
        let (dev, ino) =
            crate::services::tui_o::shadow::capture::file_identity(&transcript.metadata().unwrap());
        crate::domain::human_input::native_source::Source {
            origin: crate::domain::human_input::native_source::Source::origin(
                json!({
                    "host": "herdr_core", "root": runtime, "owner": logical, "execution_nonce": hosted::EXECUTION,
                }),
                "claude".into(),
                "native".into(),
                transcript,
            ),
            file: [dev, ino],
            offset: 0,
            binding_watermark: None,
        }
    };
    use crate::services::turn_orchestrator::native_settlement::{AttemptPhase, Disposition};
    let committed = matches!(variant, 3 | 6);
    let mut source = make_source("restarted-source.jsonl");
    let mut prior = if matches!(variant, 2 | 5) {
        make_source("previous-source.jsonl")
    } else {
        source.clone()
    };
    if variant == 2 {
        prior.target["owner"] = json!("AgentDesk-claude-before-rename");
    }
    prior.target["execution_nonce"] = json!("previous-execution");
    let recent = (chrono::Utc::now().timestamp_millis() as u64 - 1420070400000) << 22;
    let (old, old_key) = r3_reserve_at(
        &shared,
        channel,
        (recent, "already submitted", None),
        "previous-held",
        &prior,
        false,
        true,
    )
    .await;
    if matches!(variant, 2 | 5) {
        shared
            .restart
            .native_channel_owners
            .get()
            .unwrap()
            .bind_source(channel, &old, prior.clone(), 1)
            .await
            .unwrap();
    }
    r3_keyed(&shared, channel, &old, &old_key).await;
    let clear_idle = async |shared: &Arc<SharedData>| {
        let http = Arc::new(poise::serenity_prelude::Http::new(""));
        let report = await_within(
            clear_channel_session_state(
                turn_io(&http),
                shared,
                &ProviderKind::Claude,
                ChannelId::new(channel),
                "/clear",
            ),
            WAIT_CAP,
        )
        .await
        .unwrap();
        assert!(report.confirmed(), "{report:?}");
        assert!(rig.writes().is_empty());
        let notices: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox")
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
        assert_eq!(notices, 0);
        assert_ne!(
            persisted_holds_input(&ProviderKind::Claude, &shared.token_hash)
                .unwrap()
                .get(&channel),
            Some(&Some(true))
        );
    };
    use crate::services::chat::finish::active_supply::port;
    use crate::services::tui_o::{shadow::ShadowProvider, writer::binding::ChannelBindingLog};
    let retry = async |shared: &Arc<SharedData>| {
        let bindings = Arc::new(ChannelBindingLog::new(channel, ShadowProvider::Claude));
        port(channel, shared.clone(), bindings).inner.retry().await;
    };
    if committed {
        let owner = shared
            .restart
            .native_channel_owners
            .get()
            .unwrap()
            .channel(channel)
            .await
            .unwrap();
        let mut state = owner.lock().await;
        let mut ticket = state.native_ticket(&old).unwrap();
        ticket.source = Some(prior);
        let evidence = serde_json::from_value(json!({
            "namespace": old.namespace, "ticket": ticket, "range":[0,1],
            "disposition":"withdrawn_not_executed"
        }))
        .unwrap();
        let (command, capture) = capture_evidence(
            state.settlement().attempt(&old).unwrap(),
            &old,
            &evidence,
            None,
            false,
        )
        .unwrap();
        state
            .publish_effect(old.clone(), command, capture)
            .await
            .unwrap();
        drop(state);
        if channel == T2_CHANNEL + 6 {
            retry(&shared).await;
            let notices: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox")
                .fetch_one(&fixture.pool)
                .await
                .unwrap();
            assert_eq!(notices, 0);
            assert!(matches!(
                owner.lock().await.settlement().attempt(&old).unwrap().phase,
                AttemptPhase::Retired {
                    disposition: Disposition::Withdrawn,
                    ..
                }
            ));
            use crate::domain::host_observation::EffortResume;
            use crate::services::chat::runtime_store::channel_prefs::{
                TerminalMove, begin_terminal_move, terminal_moves,
            };
            use crate::services::session_host::{HostKind, thread_host};
            let mut note = TerminalMove {
                provider: String::new(),
                was_screen: false,
                host: HostKind::HerdrCore.as_str().into(),
                resume: Some(EffortResume {
                    original: None,
                    operation: "terminal-switch".into(),
                    native_session: "native".into(),
                    retired_nonce: hosted::EXECUTION.into(),
                    required: true,
                }),
                mode: None,
            };
            begin_terminal_move(&fixture.pool, channel, &note)
                .await
                .unwrap();
            thread_host::begin_switch(channel, HostKind::HerdrCore, note.resume.take());
            clear_idle(&shared).await;
            assert_eq!(
                terminal_moves(&fixture.pool).await.unwrap(),
                [(channel, Ok(note))]
            );
            thread_host::end_switch(channel, false);
            return;
        }
    }
    let delete_session = async || {
        let deleted = sqlx::query("DELETE FROM sessions WHERE session_key = $1")
            .bind(&locator)
            .execute(&fixture.pool)
            .await
            .unwrap();
        assert_eq!(deleted.rows_affected(), 1);
    };
    if variant == 5 {
        delete_session().await;
    }
    let recover_previous = async || {
        let discord = chat::test_fixtures::discord_http::MockDiscord::channel(channel).await;
        let _rest = chat::outbound::test_rest::install(discord.http.clone());
        retry(&shared).await;
        let sent = discord.successful_requests_for(channel);
        let notices: Vec<_> = sent
            .iter()
            .filter(|r| r.starts_with("POST ") && r.contains("이 글에 대한 답을 마치지 못했어요"))
            .collect();
        assert_eq!(notices.len(), 1, "variant {variant}: {sent:?}");
        assert!(
            notices[0].contains(&recent.to_string()) && notices[0].contains("already submitted")
        );
        let sources = v2_held_sources(
            &shared.provider,
            &shared.token_hash,
            ChannelId::new(channel),
        );
        assert!(
            sources.delivered.contains(&recent),
            "variant {variant} did not release the previous input"
        );
        sources.owed
    };
    if matches!(variant, 2 | 5) {
        assert!(recover_previous().await.is_empty());
        assert!(rig.writes().is_empty());
    }
    if variant == 5 {
        clear_idle(&shared).await;
        return;
    }
    if executed || variant == 9 {
        source.target["execution_nonce"] = json!("older-primary");
        if variant == 8 {
            source.target["host"] = json!("tmux");
        }
    }
    if unverified_host {
        source.target["host"] = json!("tmux");
        source.target["execution_nonce"] = json!("unverified-execution");
    }
    let message = recent + 1;
    let text = "한국어 원본 입력";
    let mut input = b2b_context(channel, message);
    input.tmux_session_name = Some(logical.into());
    input.session_key = Some(locator.clone());
    let (attempt, reservation) = r3_reserve_at(
        &shared,
        channel,
        (message, text, (variant != 9).then(|| input.stored())),
        "restarted-clear",
        &source,
        true,
        true,
    )
    .await;
    let owners = shared.restart.native_channel_owners.get().unwrap();
    owners
        .bind_source(channel, &attempt, source, 1)
        .await
        .unwrap();
    r3_keyed(&shared, channel, &attempt, &reservation).await;
    if unverified_host {
        use crate::services::tui_input::human_frame::history::v2::Registry;
        if variant == 11 {
            drop(shared);
            let restarted = r3_boot(&runtime, &fixture.singleton, &fixture.pool, 2);
            let owner = restarted
                .restart
                .native_channel_owners
                .get()
                .unwrap()
                .channel(channel)
                .await
                .unwrap();
            retry(&restarted).await;
            let state = owner.lock().await;
            assert!(matches!(
                state.settlement().attempt(&attempt).unwrap().phase,
                AttemptPhase::Keyed { .. }
            ));
            assert!(!state.settlement().queue_eligible(&attempt));
            return;
        }
        let owner = owners.channel(channel).await.unwrap();
        let entry = Fixture {
            ticket: owner.lock().await.native_ticket(&attempt).unwrap(),
            history: Registry::at(fixture.root.join("frames.json")),
            input: serde_json::Value::Null,
        };
        let (key, actor) = b2b_active(&entry, &shared).await;
        assert_eq!(key.generation, shared.restart.current_generation);
        assert_eq!(recover_previous().await, [message]);
        let current = shared.mailbox(key.channel_id).try_snapshot().await.unwrap();
        assert!(
            current
                .cancel_token
                .as_ref()
                .is_some_and(|token| Arc::ptr_eq(token, &actor))
        );
        let state = owner.lock().await;
        assert!(matches!(
            state.settlement().attempt(&attempt).unwrap().phase,
            AttemptPhase::Keyed { .. }
        ));
        drop(state);
        if variant == 10 {
            delete_session().await;
            retry(&shared).await;
            assert!(matches!(
                owner
                    .lock()
                    .await
                    .settlement()
                    .attempt(&attempt)
                    .unwrap()
                    .phase,
                AttemptPhase::Keyed { .. }
            ));
        }
        return;
    }
    if variant >= 13 {
        use crate::services::chat::actions::ClearCommand;
        use crate::services::tui_input::human_frame::history::v2::Registry;
        use crate::services::turn_orchestrator::native_settlement::{ClearAck, ClearEvent};
        let owner = owners.channel(channel).await.unwrap();
        let entry = Fixture {
            ticket: owner.lock().await.native_ticket(&attempt).unwrap(),
            history: Registry::at(fixture.root.join("frames.json")),
            input: serde_json::Value::Null,
        };
        let (key, actor) = b2b_active(&entry, &shared).await;
        let mailbox = shared.mailbox(key.channel_id);
        let http = Arc::new(poise::serenity_prelude::Http::new(""));
        let clear = async |command: ClearCommand| {
            command
                .run(
                    &turn_io(&http),
                    &shared,
                    &ProviderKind::Claude,
                    key.channel_id,
                    "7",
                    Vec::new(),
                )
                .await
                .unwrap()
        };
        rig.core.reachable(false);
        let failed = clear(ClearCommand::Slash(2)).await;
        rig.core.reachable(true);
        assert!(!failed.confirmed());
        retry(&shared).await;
        assert!(!rig.pane_gone());
        assert!(rig.writes().is_empty());
        let ids = crate::db::dispatched_sessions::load_provider_session_ids_pg(
            &fixture.pool,
            &locator,
            Some("claude"),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(ids.claude_session_id.is_none() && ids.raw_provider_session_id.is_none());
        let current = mailbox.snapshot().await;
        assert!(current.holds_input());
        assert_eq!(
            current.cancel_token.as_ref().unwrap().turn_nonce(),
            actor.turn_nonce()
        );
        if variant != 13 {
            adk_chat::services::chat::finish::active_supply::cancel_captured(&owner, &attempt)
                .await
                .unwrap();
            let mut state = owner.lock().await;
            let permit = state.settlement().clear_permit().unwrap();
            state
                .commit_clear(ClearEvent::Ack(permit, ClearAck::Cancelled))
                .await
                .unwrap();
            drop(state);
            assert!(
                !shared
                    .native_effects()
                    .drive(&owner, &attempt)
                    .await
                    .unwrap()
            );
            assert!(mailbox.snapshot().await.holds_input());
            match variant {
                14 => {
                    let report = clear(ClearCommand::Slash(2)).await;
                    assert!(report.confirmed(), "{report:?}");
                }
                _ => {
                    let registry =
                        Arc::new(crate::services::chat::outbound::registry::new_registry());
                    crate::services::chat::host_teardown_gate::test_support::allow_channels(
                        &shared,
                        &[channel],
                    )
                    .await;
                    registry.register("claude".into(), shared.clone()).await;
                    sqlx::query("UPDATE sessions SET status = 'turn_active', last_heartbeat = NOW() WHERE session_key = $1")
                        .bind(&locator).execute(&fixture.pool).await.unwrap();
                    let mut config = crate::config::Config::default();
                    config.server.auth_token = Some("clear-retry".into());
                    let app = crate::server::routes::cancel_route_test_app(
                        config,
                        Some(fixture.pool.clone()),
                        Some(registry),
                        hosted::NODE,
                    );
                    let (_, _rest) =
                        crate::services::chat::outbound::test_rest::recording_mock(7000, channel)
                            .await;
                    let (uri, payload) = if variant == 15 {
                        (
                            format!("/channels/{channel}/clear"),
                            json!({"reason":"retry","provider":"claude"}),
                        )
                    } else {
                        (format!("/turns/{channel}/cancel?force=true"), json!({}))
                    };
                    let (status, body) = crate::server::routes::cancel_route_test_post(
                        &app,
                        &uri,
                        &[
                            ("authorization", "Bearer clear-retry"),
                            ("content-type", "application/json"),
                        ],
                        &payload.to_string(),
                    )
                    .await;
                    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
                    if variant == 15 {
                        assert_eq!(body["cleared"], true, "{body}");
                        assert_eq!(body["turn_stopped"], true, "{body}");
                    } else {
                        assert_eq!(body["termination"]["result"], "retired", "{body}");
                    }
                }
            }
            assert!(rig.pane_gone());
            let state = mailbox.snapshot().await;
            assert!(state.cancel_token.is_none() && !state.holds_input());
            return;
        }
    }
    if executed || variant == 13 {
        use crate::db::session_transcripts::capture_native_transcript_revision;
        use crate::services::tui_input::human_frame::history::v2::Registry;
        use crate::services::turn_orchestrator::native_settlement as settlement;
        use sha2::{Digest, Sha256};
        let owner = owners.channel(channel).await.unwrap();
        let mut store = owner.lock().await;
        let entry = Fixture {
            ticket: store.native_ticket(&attempt).unwrap(),
            history: Registry::at(fixture.root.join("frames.json")),
            input: serde_json::Value::Null,
        };
        let proof = proof_in(
            &entry,
            &attempt.namespace,
            Some("already answered"),
            self::Disposition::Executed,
        );
        let (row, end) = proof.membership_range.unwrap();
        let source = entry.ticket.source.as_ref().unwrap();
        let receipt = settlement::Receipt {
            source: settlement::SourceId {
                path: source.transcript.display().to_string(),
                ino: source.file[1],
            },
            generation: shared.restart.current_generation,
            kind: settlement::ReceiptKind::User,
            row,
            end,
        };
        assert!(
            store
                .record_exact_receipt(
                    &attempt,
                    &entry.ticket,
                    receipt,
                    "own",
                    &hex::encode(Sha256::digest(text.as_bytes())),
                    proof.range.1
                )
                .await
                .unwrap()
        );
        let version =
            capture_native_transcript_revision(&fixture.pool, &turn(&input), &channel.to_string())
                .await
                .unwrap();
        let (command, capture) = capture_evidence(
            store.settlement().attempt(&attempt).unwrap(),
            &attempt,
            &proof,
            Some(version),
            false,
        )
        .unwrap();
        store
            .publish_effect(attempt.clone(), command, capture)
            .await
            .unwrap();
        drop(store);
        if variant == 13 {
            assert!(
                shared
                    .native_effects()
                    .drive(&owner, &attempt)
                    .await
                    .unwrap()
            );
            let state = shared.mailbox(ChannelId::new(channel)).snapshot().await;
            assert!(state.cancel_token.is_none() && !state.holds_input());
            let outcome: String =
                sqlx::query_scalar("SELECT terminal_outcome FROM turns WHERE turn_id=$1")
                    .bind(turn(&input))
                    .fetch_one(&fixture.pool)
                    .await
                    .unwrap();
            assert_eq!(outcome, "completed");
            retry(&shared).await;
            assert!(rig.pane_gone());
            return;
        }
        drop(owner);
        drop(shared);
        let restarted = r3_boot(&runtime, &fixture.singleton, &fixture.pool, 2);
        clear_idle(&restarted).await;
        let owner = restarted
            .restart
            .native_channel_owners
            .get()
            .unwrap()
            .channel(channel)
            .await
            .unwrap();
        let state = owner.lock().await;
        assert!(matches!(
            state.settlement().attempt(&attempt).unwrap().phase,
            AttemptPhase::Retired {
                disposition: Disposition::Executed,
                ..
            }
        ));
        assert!(!state.settlement().queue_eligible(&attempt));
        return;
    }
    if idle_primary {
        clear_idle(&shared).await;
        return;
    }
    let refused: crate::services::turn_orchestrator::PendingQueueItem =
        serde_json::from_value(json!({
            "author_id": 7, "message_id": message + 1, "channel_id": channel,
            "text": "refused input", "queued_generation": 1,
        }))
        .unwrap();
    shared
        .mailbox(ChannelId::new(channel))
        .v2_request(move |slot| {
            let owner = slot.as_mut().unwrap();
            assert!(owner.enqueue(&refused).map_err(String::from)?);
            let front = owner.front().ok_or("refused front missing")?;
            owner.grant_front(&front)?;
            owner
                .claim_turn(front.1.message_id, &front)
                .ok_or("refused claim missing")?;
            let number = owner.claim_number();
            owner
                .start_failed(
                    &front,
                    number,
                    std::slice::from_ref(&front.1),
                    crate::services::turn_orchestrator::queued_head::v2_types::StartFailureKind::ProviderUnsupported,
                    "fixture refusal",
                )?
                .map(drop)
                .ok_or_else(|| "refusal not committed".to_owned())
        })
        .await
        .unwrap();
    let token = shared.token_hash.clone();
    let held = || persisted_holds_input(&ProviderKind::Claude, &token).unwrap();
    assert_eq!(held().get(&channel), Some(&Some(true)));
    let turn_id = crate::db::turns::discord_turn_id(channel, message);
    drop(shared);
    let shared = r3_boot(&runtime, &fixture.singleton, &fixture.pool, 2);

    let stamp = runtime.join(format!(
        "runtime/native-settlement/claude~{token}/{channel}.active"
    ));
    assert!(stamp.is_file());
    if channel == T2_CHANNEL + 2 {
        let recovery = shared.clone();
        crate::services::chat::session_termination::probe_after_capture(Box::new(move || {
            Box::pin(async move {
                recovery.resume_clear(ChannelId::new(channel)).await;
            })
        }));
    }
    let _trace = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::ERROR)
            .with_ansi(false)
            .with_test_writer()
            .finish(),
    );
    let http = Arc::new(poise::serenity_prelude::Http::new(""));
    let report = await_within(
        clear_channel_session_state(
            turn_io(&http),
            &shared,
            &ProviderKind::Claude,
            ChannelId::new(channel),
            "/clear",
        ),
        WAIT_CAP,
    )
    .await
    .unwrap();
    assert!(report.confirmed(), "{report:?}");
    assert_eq!(
        rig.writes(),
        [(hosted::SINGLE_PANE_TERMINATION.to_owned(), pane)]
    );
    let owner = shared
        .restart
        .native_channel_owners
        .get()
        .unwrap()
        .existing(channel)
        .await
        .unwrap()
        .unwrap();
    assert!(
        !owner
            .lock()
            .await
            .settlement()
            .attempt(&attempt)
            .unwrap()
            .phase
            .unresolved()
    );
    {
        let store = owner.lock().await;
        let phase = &store.settlement().attempt(&old).unwrap().phase;
        assert!(
            matches!(phase, AttemptPhase::Retired { disposition, .. }
            if !committed || *disposition == Disposition::Withdrawn),
            "{phase:?}"
        );
        assert!(!store.settlement().queue_eligible(&old));
    }
    let notices: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(notices, 0);
    let outcome: String = sqlx::query_scalar("SELECT terminal_outcome FROM turns WHERE turn_id=$1")
        .bind(&turn_id)
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(outcome, "cancelled");
    assert!(stamp.is_file());
    assert!(matches!(held().get(&channel), None | Some(Some(false))));
}

async fn queued_t2_clear(
    rig: &crate::services::chat::krx_session_host_test_host::hosted_termination_rig::P11TerminationRig,
    channel: u64,
    executed: bool,
    joined_case: bool,
) {
    use crate::db::session_transcripts::capture_native_transcript_revision;
    use crate::domain::human_input::native_source::Source;
    use crate::services::chat::{
        actions::clear_channel_session_state,
        finish::{
            cleanup::{begin_reaction_cleanup_recording, take_reaction_cleanup_records},
            native_effects::capture_evidence,
        },
        host_teardown_gate::test_support::channel_key,
        krx_session_host_test_host::hosted_termination_rig as hosted,
        queue_dispatch::persistence_context,
    };
    use crate::services::tui_input::human_frame::history::v2::Registry;
    use crate::services::turn_orchestrator::{PendingQueueItem, native_settlement as owner};
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within, poll_within};
    use sha2::{Digest, Sha256};

    let fixture = CompletionFixture::in_runtime(TestRuntimeRootGuard::with_isolated_config()).await;
    std::fs::create_dir_all(&fixture.root).unwrap();
    let runtime = fixture._runtime.path().canonicalize().unwrap();
    let shared = r3_boot(&runtime, &fixture.singleton, &fixture.pool, 1);
    shared.turn_view_reconciler.record_test_reactions(
        crate::services::chat::outbound::bot_http::test_outbound(Arc::new(
            poise::serenity_prelude::Http::new(""),
        )),
    );
    let readiness = crate::services::tui_o::writer::host::process_readiness();
    let _hosted = readiness.claim_for_test(channel);
    let channel_id = ChannelId::new(channel);
    let logical = "AgentDesk-claude-t2-clear";
    let locator = channel_key(&shared, logical);
    let selected = "native";
    let record = rig.record(&shared.token_hash, &locator);
    let launch = hosted::claude_launch(&record, selected);
    let _switches = rig
        .bind_as(
            &fixture.pool,
            (&shared.token_hash, &locator),
            hosted::HostedState::Bound,
            "claude",
            &launch.path,
        )
        .await;
    let pane = record.location.clone().unwrap().pane_id;
    let exact_close = [(hosted::SINGLE_PANE_TERMINATION.to_owned(), pane)];
    sqlx::query(
        "UPDATE sessions SET claude_session_id = $2, raw_provider_session_id = $2,
         claude_session_id_recorded_at = NOW() WHERE session_key = $1",
    )
    .bind(&locator)
    .bind(selected)
    .execute(&fixture.pool)
    .await
    .unwrap();

    let transcript_path = fixture.root.join("t2-source.jsonl");
    std::fs::write(&transcript_path, "").unwrap();
    let (dev, ino) = crate::services::tui_o::shadow::capture::file_identity(
        &transcript_path.metadata().unwrap(),
    );
    let source = Source {
        origin: Source::origin(
            json!({
                "host": "herdr_core", "root": runtime, "owner": logical, "execution_nonce": hosted::EXECUTION,
            }),
            "claude".into(),
            selected.into(),
            transcript_path,
        ),
        file: [dev, ino],
        offset: 0,
        binding_watermark: None,
    };
    let mut turn_context = b2b_context(channel, channel + 1);
    turn_context.tmux_session_name = Some(logical.into());
    turn_context.session_key = Some(locator.clone());
    let turn_id = turn(&turn_context);
    let (attempt, reservation) = r3_reserve_at(
        &shared,
        channel,
        (
            turn_context.user_msg_id,
            &turn_context.user_text,
            Some(turn_context.stored()),
        ),
        "t2-clear",
        &source,
        true,
        true,
    )
    .await;
    let owners = shared.restart.native_channel_owners.get().unwrap();
    owners
        .bind_source(channel, &attempt, source.clone(), 1)
        .await
        .unwrap();
    r3_keyed(&shared, channel, &attempt, &reservation).await;
    let owner = owners.channel(channel).await.unwrap();
    let input = Fixture {
        ticket: owner.lock().await.native_ticket(&attempt).unwrap(),
        history: Registry::at(fixture.root.join("frames.json")),
        input: serde_json::Value::Null,
    };
    let (key, _) = b2b_active(&input, &shared).await;

    let joined = key.user_msg_id + 1;
    let waiting = key.user_msg_id + if joined_case { 2 } else { 1 };
    let mailbox = shared.mailbox(channel_id);
    if joined_case {
        use std::io::Write;
        let opening = json!({"type":"user", "uuid":"own", "sessionId":"native", "message":{"content":turn_context.user_text}});
        std::fs::write(&source.transcript, format!("{opening}\n")).unwrap();
        let mut joined_source = source.clone();
        joined_source.offset = std::fs::metadata(&source.transcript).unwrap().len();
        let body = "joined paste";
        let (peer, peer_key) = r3_reserve_at(
            &shared,
            channel,
            (joined, body, None),
            "t2-clear-joined",
            &joined_source,
            false,
            true,
        )
        .await;
        owners
            .bind_source(channel, &peer, joined_source, 1)
            .await
            .unwrap();
        r3_keyed(&shared, channel, &peer, &peer_key).await;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&source.transcript)
            .unwrap();
        for row in [
            json!({"type":"queue-operation", "operation":"enqueue", "sessionId":"native", "content":body}),
            json!({"type":"queue-operation", "operation":"remove", "sessionId":"native", "content":body, "reason":"absorbed_mid_turn"}),
            json!({"type":"attachment", "uuid":"own-command", "sessionId":"native", "attachment":{"type":"queued_command", "prompt":body, "commandMode":"prompt", "origin":{"kind":"human"}}}),
            json!({"type":"assistant", "uuid":"own-answer", "sessionId":"native", "apiBlockIndex":0, "message":{"id":"own-answer", "role":"assistant", "stop_reason":"end_turn", "content":[{"type":"text", "text":"the absorbed answer"}]}}),
        ] {
            writeln!(file, "{row}").unwrap();
        }
        drop(file);
        let mut capture =
            SupplyCapture::new(&input, &fixture.root.join("clear-joined-writer"), true);
        capture.poll(&shared).await;
        assert!(matches!(
            owner
                .lock()
                .await
                .settlement()
                .attempt(&peer)
                .unwrap()
                .phase,
            owner::AttemptPhase::Receipted { .. }
        ));
        assert!(
            shared
                .turn_view_reconciler
                .ops()
                .iter()
                .any(|op| op.target.message_id.get() == joined && op.emoji == '➕' && op.add)
        );
    }
    let item: PendingQueueItem = serde_json::from_value(json!({
        "author_id": 7, "message_id": waiting, "channel_id": channel,
        "text": "waiting original", "queued_generation": 1,
    }))
    .unwrap();
    assert!(
        mailbox
            .v2_request(move |slot| slot.as_mut().unwrap().enqueue(&item).map_err(String::from))
            .await
            .unwrap()
    );
    queued_view(&shared, channel, waiting, key.generation).await;
    let queued = |shared: Arc<SharedData>| async move {
        let persistence = persistence_context(&shared, &ProviderKind::Claude, channel_id);
        let mailbox = shared.mailbox(channel_id);
        mailbox
            .v2_ensure_channel(&persistence, channel_id)
            .await
            .unwrap();
        mailbox
            .v2_request(move |slot| {
                slot.as_mut()
                    .unwrap()
                    .capture_native_clear(&persistence, channel_id, |_| false)
                    .map(|(queue, _)| queue.originals())
            })
            .await
            .unwrap()
    };
    let originals = std::collections::BTreeSet::from([waiting]);
    assert_eq!(queued(shared.clone()).await, originals);

    let evidence = (!joined_case).then(|| {
        proof_in(
            &input,
            &attempt.namespace,
            Some("queued T2"),
            Disposition::Executed,
        )
    });
    let receipt = evidence.as_ref().map(|evidence| {
        let (start, end) = evidence.membership_range.unwrap();
        owner::Receipt {
            source: owner::SourceId {
                path: source.transcript.display().to_string(),
                ino,
            },
            generation: key.generation,
            kind: owner::ReceiptKind::User,
            row: start,
            end,
        }
    });
    let frame = hex::encode(Sha256::digest(turn_context.user_text.as_bytes()));
    if executed {
        let evidence = evidence.as_ref().unwrap();
        let version =
            capture_native_transcript_revision(&fixture.pool, &turn_id, &channel.to_string())
                .await
                .unwrap();
        let mut store = owner.lock().await;
        assert!(
            store
                .record_exact_receipt(
                    &attempt,
                    &input.ticket,
                    receipt.clone().unwrap(),
                    "own",
                    &frame,
                    evidence.range.1
                )
                .await
                .unwrap()
        );
        let (command, capture) = capture_evidence(
            store.settlement().attempt(&attempt).unwrap(),
            &attempt,
            evidence,
            Some(version),
            true,
        )
        .unwrap();
        store
            .publish_effect(attempt.clone(), command, capture)
            .await
            .unwrap();
    }
    let mut latch = if executed {
        let mut tx = fixture.pool.begin().await.unwrap();
        sqlx::query(
        "INSERT INTO turns (turn_id, channel_id, started_at, finished_at) VALUES ($1, $2, NOW(), NOW())",
    )
    .bind(&turn_id)
    .bind(channel.to_string())
    .execute(&mut *tx)
    .await
    .unwrap();
        Some(tx)
    } else {
        None
    };
    let _host = joined_case.then(|| {
        let host = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_INSTANCE_ID",
            std::ffi::OsStr::new(&record.owner.owner_node),
        );
        hosted::bind_claude_source(&record, selected, &source.transcript);
        host
    });
    let unread_end = channel == T2_CHANNEL + 18;
    if unread_end {
        use std::io::Write;
        let end = json!({"type":"system", "subtype":"turn_duration", "sessionId":"native"});
        let file = std::fs::OpenOptions::new()
            .append(true)
            .open(&source.transcript);
        writeln!(file.unwrap(), "{end}").unwrap();
    }
    let end_check = (!executed).then(|| rig.pause_end_check());
    begin_reaction_cleanup_recording();
    let clear = tokio::spawn({
        let shared = shared.clone();
        async move {
            let http = Arc::new(poise::serenity_prelude::Http::new(""));
            clear_channel_session_state(
                turn_io(&http),
                &shared,
                &ProviderKind::Claude,
                channel_id,
                "/clear",
            )
            .await
            .unwrap()
        }
    });
    if let Some(latch) = latch.take() {
        poll_within(
            async || {
                let waiting: bool = sqlx::query_scalar(
                    "SELECT EXISTS (
                   SELECT 1 FROM pg_stat_activity WHERE datname = current_database()
                   AND wait_event_type = 'Lock' AND query LIKE 'INSERT INTO turns%')",
                )
                .fetch_one(&fixture.pool)
                .await
                .map_err(|e| e.to_string())?;
                waiting
                    .then_some(())
                    .ok_or_else(|| "clear not waiting on prior receipt".into())
            },
            WAIT_CAP,
            "T2 execution receipt",
        )
        .await
        .unwrap();
        let store = owner.lock().await;
        assert!(
            store
                .settlement()
                .clear_fence()
                .unwrap()
                .discarded()
                .is_none()
        );
        assert!(!store.settlement().clear_removal_ready());
        drop(store);
        assert!(rig.writes().is_empty());
        assert_eq!(queued(shared.clone()).await, originals);
        let ids = crate::db::dispatched_sessions::load_provider_session_ids_pg(
            &fixture.pool,
            &locator,
            Some("claude"),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(ids.claude_session_id.as_deref(), Some(selected));
        assert!(transcript(&fixture.pool, &turn_id).await.is_none());
        assert_eq!(
            sqlx::query("UPDATE sessions SET last_heartbeat = NOW() WHERE session_key = $1")
                .bind(&locator)
                .execute(&fixture.pool)
                .await
                .unwrap()
                .rows_affected(),
            1,
        );
        latch.rollback().await.unwrap();
    }
    if let Some(hosted::EndCheckPause { arrived, release }) = end_check {
        await_within(arrived, WAIT_CAP).await.unwrap();
        let state = owner.lock().await;
        let progress = state.settlement().clear_fence().unwrap();
        assert!(!progress.cancelled());
        assert!(!progress.confirmed());
        assert!(take_reaction_cleanup_records().is_empty());
        begin_reaction_cleanup_recording();
        drop(state);
        release.send(()).unwrap();
    }
    let report = await_within(clear, WAIT_CAP).await.unwrap();
    assert!(report.confirmed(), "{report:?}");
    let answered = executed || unread_end;
    poll_within(
        async || {
            let ops = shared.turn_view_reconciler.ops();
            let shown = ['✅', '🛑'].map(|mark| {
                ops.iter().any(|op| {
                    op.target.message_id.get() == key.user_msg_id && op.emoji == mark && op.add
                })
            });
            (shown == [answered, !answered])
                .then_some(())
                .ok_or_else(|| format!("answered={answered} marks={shown:?}"))
        },
        WAIT_CAP,
        "a cleared input shows how its answer ended",
    )
    .await
    .unwrap();
    if unread_end {
        return fixture.close().await;
    }
    assert!(report.stopped_turn(), "{report:?}");
    if joined_case {
        let ends = crate::services::tui_o::store::clear_end::read(&runtime, channel).unwrap();
        assert_eq!(
            ends.len(),
            1,
            "a cleared session must not look like direct input"
        );
        assert_eq!(ends[0].basis, "confirmed_clear");
        assert_eq!(ends[0].execution_nonce, hosted::EXECUTION);
        assert_eq!(ends[0].source.path, source.transcript);
    }
    if !executed && !joined_case {
        assert!(
            owner
                .lock()
                .await
                .record_exact_receipt(
                    &attempt,
                    &input.ticket,
                    receipt.unwrap(),
                    "own",
                    &frame,
                    evidence.as_ref().unwrap().range.1
                )
                .await
                .is_err()
        );
    }
    let mut reactions: Vec<_> = take_reaction_cleanup_records()
        .iter()
        .map(|record| record.message_id)
        .collect();
    reactions.sort_unstable();
    let mut cleared = vec![waiting];
    if !executed {
        cleared.push(key.user_msg_id);
    }
    if joined_case {
        cleared.push(joined);
    }
    cleared.sort_unstable();
    assert_eq!(reactions, cleared);
    assert_eq!(report.discarded_count(), Some(1));
    assert_eq!(rig.writes(), exact_close);
    assert_eq!(
        hosted::row(&fixture.pool, &locator).await,
        Some((hosted::HostedState::Retired, hosted::EXECUTION.into())),
    );
    assert!(!hosted::held());
    assert!(mailbox.snapshot().await.cancel_token.is_none());
    assert!(queued(shared.clone()).await.is_empty());
    assert!(
        !mailbox
            .v2_request(|slot| Ok(slot.as_ref().unwrap().has_native_held()))
            .await
            .unwrap()
    );

    let (permit, exact, request) = {
        let mut store = owner.lock().await;
        let state = store.settlement();
        let progress = state.clear_fence().unwrap();
        assert_eq!(progress.discarded(), Some(&originals));
        assert_eq!(
            progress.selector_result(),
            Some(owner::SelectorResult::Reset)
        );
        assert_eq!(progress.cancelled(), !executed);
        assert!(!state.queue_eligible(&attempt));
        assert_eq!(state.pending_effects().count(), 0);
        let permit = state.clear_permit().unwrap();
        let exact = progress.host_result().unwrap().clone();
        assert!(matches!(&exact, owner::ClearHostResult::ExactEnd(end)
        if end.locator == locator && end.execution.execution_nonce == hosted::EXECUTION));
        let request = progress.fence().request;
        let owner::ClearHostResult::ExactEnd(mut other) = exact.clone() else {
            unreachable!();
        };
        other.execution.execution_nonce = "successor".into();
        assert!(
            store
                .commit_clear(owner::ClearEvent::Ack(
                    permit,
                    owner::ClearAck::Host(owner::ClearHostResult::ExactEnd(other)),
                ))
                .await
                .is_err()
        );
        (permit, exact, request)
    };
    let selector: (Option<String>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT claude_session_id, raw_provider_session_id, provider_resume_fence->>'token'
     FROM sessions WHERE session_key = $1",
    )
    .bind(&locator)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(selector, (None, None, Some(request.to_string())));

    let result = || async {
        let receipt: (String, String) =
            sqlx::query_as("SELECT terminal_outcome, xmin::text FROM turns WHERE turn_id = $1")
                .bind(&turn_id)
                .fetch_one(&fixture.pool)
                .await
                .unwrap();
        let transcript: Vec<(i64, String, String)> = sqlx::query_as(
            "SELECT id, xmin::text, assistant_message FROM session_transcripts WHERE turn_id = $1",
        )
        .bind(&turn_id)
        .fetch_all(&fixture.pool)
        .await
        .unwrap();
        (receipt, transcript)
    };
    let before = result().await;
    assert_eq!(before.0.0, if executed { "completed" } else { "cancelled" });
    assert_eq!(before.1.len(), usize::from(executed));
    if executed {
        assert!(before.1[0].2.contains("queued T2"));
    }

    drop(mailbox);
    drop(owner);
    drop(shared);
    let reboot = r3_boot(&runtime, &fixture.singleton, &fixture.pool, 2);
    let owner = reboot
        .restart
        .native_channel_owners
        .get()
        .unwrap()
        .existing(channel)
        .await
        .unwrap()
        .unwrap();
    {
        let mut state = owner.lock().await;
        assert!(state.settlement().clear_fence().unwrap().confirmed());
        assert_ne!(state.settlement().clear_permit(), Some(permit));
        assert!(
            state
                .commit_clear(owner::ClearEvent::Ack(permit, owner::ClearAck::Host(exact)))
                .await
                .is_err()
        );
    }
    assert!(
        reboot
            .native_effects()
            .drive(&owner, &attempt)
            .await
            .unwrap()
    );
    assert!(queued(reboot.clone()).await.is_empty());
    assert_eq!(result().await, before);
    assert_eq!(rig.writes(), exact_close);
    fixture.close().await;
}

#[test]
fn native_8148_completion_records_only_its_own_run_once_pg() {
    if queued_t2_clear_child() {
        return;
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(completion_records_only_its_own_run_once());
    queued_t2_clear_children(
        concat!(
            module_path!(),
            "::native_8148_completion_records_only_its_own_run_once_pg"
        ),
        0..13,
    );
    queued_t2_clear_children(
        concat!(
            module_path!(),
            "::native_8148_completion_records_only_its_own_run_once_pg"
        ),
        17..19,
    );
}

#[test]
fn failed_clear_keeps_membership_and_allows_stale_turn_recovery_pg() {
    if !queued_t2_clear_child() {
        queued_t2_clear_children(
            concat!(
                module_path!(),
                "::failed_clear_keeps_membership_and_allows_stale_turn_recovery_pg"
            ),
            13..17,
        );
    }
}

async fn completion_records_only_its_own_run_once() {
    use crate::db::session_transcripts::{
        RecentContextBoundary, RecentContextBoundaryKind, fetch_recent_channel_prompt_context,
        record_recent_context_boundary,
    };
    use crate::services::chat::runtime_store::durable_probe::{Plan, Step, Watch};

    let fixture = CompletionFixture::new().await;
    let pool = &fixture.pool;
    let shared = with_root_ports(fixture.shared(1));
    let boundary = RecentContextBoundary {
        kind: RecentContextBoundaryKind::Cleared,
        previous_session: None,
    };
    for (index, (case, context)) in [
        ("shared", Some(true)),
        ("routine", Some(true)),
        ("covered", Some(true)),
        ("clear-fence", Some(false)),
        ("cancelled", None),
        ("unreadable", None),
    ]
    .into_iter()
    .enumerate()
    {
        let channel = 81480500 + index as u64;
        let (f, id, owner, run) = fixture.primary(&shared, channel, |_| {}).await;
        let snapshot = fixture
            .root
            .join("native-settlement")
            .join(id.namespace.replace('/', "~"))
            .join(format!("{channel}.json"));
        let channel = channel.to_string();
        let clear = || record_recent_context_boundary(Some(pool), &channel, &boundary);
        let turn_id = turn(&run);
        if case == "routine" {
            sqlx::query("INSERT INTO routines (id, script_ref, name) VALUES ('native-completion', 'fixture', 'fixture')").execute(pool).await.unwrap();
            sqlx::query("INSERT INTO routine_runs (id, routine_id, turn_id, result_json) VALUES ('run', 'native-completion', $1, $2)")
                .bind(&turn_id).bind(json!({"channel_id":channel})).execute(pool).await.unwrap();
        }
        let disposition = if case == "cancelled" {
            Disposition::Cancelled
        } else {
            Disposition::Executed
        };
        commit_fixture_effect(pool, &owner, &id, &f, Some("own answer"), disposition).await;
        match case {
            "clear-fence" => clear().await.unwrap(),
            "unreadable" => {
                std::fs::write(&f.ticket.source.as_ref().unwrap().transcript, "").unwrap()
            }
            _ => {}
        }
        let rows = || {
            sqlx::query_as::<_, (i64, String, bool)>(
                "SELECT id, assistant_message, channel_context FROM session_transcripts WHERE turn_id = $1",
            )
            .bind(&turn_id)
            .fetch_all(pool)
        };
        let port = shared.native_effects();
        owner.lock().await.claim_effect(&id).await.unwrap().unwrap();
        let failed_ack = Watch::new(
            &snapshot,
            Plan {
                fail: vec![Step::CreateTemp],
                ..Default::default()
            },
        );
        assert!(port.drive(&owner, &id).await.is_err(), "{case}");
        assert_eq!(failed_ack.count(Step::CreateTemp), 1, "{case}");
        drop(failed_ack);
        let saved = rows().await.unwrap();
        assert_eq!(saved.len(), usize::from(context.is_some()), "{case}");
        if let Some(expected) = context {
            let (_, body, channel_context) = &saved[0];
            assert!(
                body.contains("own answer") && body.contains("continued answer"),
                "{case}: {body}"
            );
            assert!(!body.contains("earlier answer"), "{case}: {body}");
            assert_eq!(*channel_context, expected, "{case}");
        }
        let cleared = matches!(case, "covered" | "clear-fence");
        if cleared {
            clear().await.unwrap();
        }
        for _ in 0..2 {
            assert!(port.drive(&owner, &id).await.unwrap(), "{case}");
            assert_eq!(rows().await.unwrap(), saved, "{case}");
        }
        if cleared {
            let (pairs, pending) = fetch_recent_channel_prompt_context(pool, &channel, 3)
                .await
                .unwrap();
            assert_eq!(pending.unwrap().kind, boundary.kind, "{case}");
            assert_eq!(pairs.len(), usize::from(case == "covered"), "{case}");
            if let Some(pair) = pairs.first() {
                assert_eq!(pair.user_message, run.user_text);
                assert_eq!(pair.assistant_message, saved[0].1);
            }
        }
    }
    fixture.close().await;
}

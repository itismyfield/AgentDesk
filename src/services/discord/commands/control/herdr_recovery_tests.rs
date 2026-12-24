//! The Herdr recovery clear's discard settles the inputs it removes, as the plain clear does.
use super::*;
use crate::services::turn_orchestrator::{QueuePersistenceContext, v2_queue};

#[tokio::test]
async fn early_hourglass_herdr_recovery_discard_removes_hourglass() {
    use crate::services::cluster::intake_turn::{IntakeRequest, TurnKind};
    use crate::services::discord::{
        host_teardown_gate::test_support::ResumeOwnerWakeProbe, queue_io::input_owner::ingress,
        runtime_store::allocate_and_publish_process_generation_for_tests,
    };
    use crate::test_support::wait::{WAIT_CAP, await_within};

    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let _generation = allocate_and_publish_process_generation_for_tests(true);
    await_within(
        async {
            let shared = crate::services::discord::make_shared_data_for_tests();
            shared
                .restart
                .reconcile_done
                .store(true, std::sync::atomic::Ordering::Release);
            let (channel, message) = (
                ChannelId::new(7_340_504),
                MessageId::new(100_000_000_839_804),
            );
            let mailbox = shared.mailbox(channel);
            let persistence =
                QueuePersistenceContext::new(&shared.provider, &shared.token_hash, None);
            mailbox
                .v2_ensure_channel(&persistence, channel)
                .await
                .unwrap();
            let (_wake, _seen) = ResumeOwnerWakeProbe::install(&shared, channel, &mailbox);
            let request = IntakeRequest {
                intake_outbox_id: None,
                channel_id: channel,
                user_msg_id: message,
                source_message_ids: vec![],
                busy_followup_retry_user_msg_id: message,
                request_owner: poise::serenity_prelude::UserId::new(7),
                request_owner_name: "author".into(),
                user_text: "waiting for the owner".into(),
                reply_to_user_message: false,
                defer_watcher_resume: false,
                wait_for_completion: false,
                merge_consecutive: false,
                reply_context: None,
                has_reply_boundary: false,
                dm_hint: None,
                turn_kind: TurnKind::Foreground,
                prompt_origin: crate::services::cluster::intake_turn::IntakePromptOrigin::Unknown,
                preserve_on_cancel: true,
            };
            assert_eq!(
                ingress::intake(
                    &shared,
                    &shared.provider,
                    &request,
                    vec![],
                    ingress::IntakeSource::Live,
                )
                .await,
                Some(ingress::Intake::Accepted),
            );
            let mut report = ClearReport::default();
            discard_waiting(
                &shared,
                &shared.provider,
                channel,
                &shared.provider.build_tmux_session_name("recovery-discard"),
                &BTreeSet::new(),
                &mut report,
            )
            .await;
            let reactions: Vec<_> = shared
                .turn_view_reconciler
                .ops()
                .into_iter()
                .filter(|op| op.target.message_id == message)
                .map(|op| (op.emoji, op.add))
                .collect();
            assert_eq!(reactions, [('⏳', true), ('⏳', false)]);
        },
        WAIT_CAP,
    )
    .await;
}

/// An origin the recovery discard removes gets its cancelled receipt and is owed no longer.
#[tokio::test(flavor = "current_thread")]
async fn the_recovery_discard_settles_each_removed_origin_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let (provider, channel) = (ProviderKind::Claude, ChannelId::new(7_340_503));
    let persistence = QueuePersistenceContext::new(&provider, &shared.token_hash, None);
    let (path, namespace) = v2_queue(&persistence, channel).unwrap();
    let mailbox = shared.mailbox(channel);
    mailbox.v2_adopt(path, namespace).await.unwrap();
    let id = 8_000_000_000_000_340_531_u64;
    let original = serde_json::from_value(serde_json::json!({"author_id":1,"message_id":id,
        "source_message_ids":[id],"channel_id":channel.get(),"queued_generation":5,"text":"x"}))
    .unwrap();
    let context =
        serde_json::json!({"origin":"headless","metadata":{"human_input":{"origin_id":"G-h"}}});
    let admitted = mailbox.v2_admit_ticket_with_context(original, "t-h".into(), context);
    admitted.await.unwrap();

    let mut report = ClearReport::default();
    discard_waiting(
        &shared,
        &provider,
        channel,
        &shared.provider.build_tmux_session_name("recovery-discard"),
        &BTreeSet::new(),
        &mut report,
    )
    .await;
    let sql = "SELECT turn_id, terminal_outcome FROM turns WHERE channel_id = $1";
    let rows: Vec<(String, Option<String>)> = sqlx::query_as(sql)
        .bind(channel.get().to_string())
        .fetch_all(&pool)
        .await
        .unwrap();
    let turn = format!("discord:{channel}:{id}");
    assert_eq!(rows, [(turn, Some("cancelled".to_string()))], "{report:?}");
    let owed = mailbox.v2_request(|slot| Ok(slot.as_ref().ok_or("no owner")?.owed_drops()));
    assert!(owed.await.unwrap().is_empty());
    pool.close().await;
    db.drop().await;
}

/// A Herdr clear forgets the provider selector only of an execution it saw retired, field by field.
mod retired_selector {
    use super::*;
    use crate::db::dispatched_sessions::hosted_execution::http_force::clear_retired_selector_pg;
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, HostedRecord, load_hosted_execution_pg,
    };
    use crate::services::discord::commands::SESSION_CLEARED_RESPONSE;
    use crate::services::discord::host_defer_gate::tests as gate;
    use crate::services::discord::krx_session_host_test_host::herdr_termination_rig as herdr;

    const SELECTOR: &str = "pre-clear-sid";
    const LIVE: u64 = 5_340_221;
    const REPLACED: u64 = 5_340_222;
    const HELD: u64 = 5_340_223;
    const EXACT: u64 = 5_340_224;
    const KEPT: u64 = 5_340_225;
    const GENERAL: u64 = 5_340_226;

    fn runtime(rig: &herdr::P11TerminationRig) -> tokio::runtime::Runtime {
        let install = rig.thread_installer();
        install();
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .on_thread_start(install)
            .build()
            .unwrap()
    }

    struct Seeded {
        db: crate::db::test_postgres_db::TestPostgresDb,
        pool: sqlx::PgPool,
        shared: Arc<crate::services::discord::SharedData>,
        channel: ChannelId,
        key: String,
        _switches: herdr::LiveSwitches,
    }

    /// The channel's execution in `state` under this runtime's root, its row holding `SELECTOR`.
    async fn seeded(
        rig: &herdr::P11TerminationRig,
        channel: u64,
        state: herdr::HostedState,
    ) -> Seeded {
        let (db, pool) = gate::postgres().await;
        let shared =
            crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let channel = ChannelId::new(channel);
        gate::map_channel(&shared, channel, "p11-clear").await;
        let key = crate::services::discord::adk_session::build_adk_session_key;
        let key = key(&shared, channel, &ProviderKind::Claude, None)
            .await
            .unwrap();
        use crate::services::tui_prompt_dedupe::binding_context::{
            BindingContext, PreparedIncarnation,
        };
        let identity = (shared.token_hash.as_str(), key.as_str());
        let record = rig.record_as(identity, state, "claude");
        let launch = PreparedIncarnation::create(BindingContext {
            schema: 1,
            provider: "claude".into(),
            created_at: chrono::Utc::now(),
            execution_nonce: record.execution_nonce.clone(),
            tmux_session: record.owner.logical_key.clone(),
            channel_id: Some(channel.get()),
            owner_runtime_root: record.owner.runtime_root,
            host: Some(record.owner.owner_node),
            expected_native_session_id: Some(SELECTOR.into()),
            launch_mode: "fresh".into(),
            provider_root: None,
            first_prompt_digest: None,
            source_policy: None,
            resume_start: None,
        })
        .unwrap();
        let switches = rig
            .bind_as(&pool, identity, state, "claude", &launch.path)
            .await;
        let root = crate::config::runtime_root().unwrap().display().to_string();
        sqlx::query("UPDATE sessions SET hosted_execution = jsonb_set(jsonb_set(hosted_execution, '{owner,runtime_root}', to_jsonb($2::text)), '{source_ref,runtime_root}', to_jsonb($2::text)), claude_session_id = $3, raw_provider_session_id = $3 WHERE session_key = $1")
            .bind(&key).bind(root).bind(SELECTOR).execute(&pool).await.unwrap();
        let seeded = Seeded {
            db,
            pool,
            shared,
            channel,
            key,
            _switches: switches,
        };
        assert_eq!(seeded.selected().await.as_deref(), Some(SELECTOR));
        seeded
    }

    impl Seeded {
        async fn bind_source(&self) -> crate::config::TestEnvVarGuard {
            use crate::services::tui_prompt_dedupe::binding_events as p5;
            let (_, record) = self.record().await;
            let host = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
                "AGENTDESK_INSTANCE_ID",
                std::ffi::OsStr::new(&record.owner.owner_node),
            );
            let channel = self.channel.get();
            let root = crate::config::runtime_root().unwrap();
            p5::set_test_root(Some(&root));
            let path = root.join("transcript.jsonl");
            std::fs::write(&path, "{}\n").unwrap();
            let source =
                crate::services::tui_o::shadow::binding_reader::source_id_for(SELECTOR, &path)
                    .unwrap();
            let now = chrono::Utc::now();
            let event = p5::BindingEvent {
                seq: 1,
                channel_id: channel,
                provider: "claude".into(),
                tmux_session: record.owner.logical_key,
                execution_nonce: Some(record.execution_nonce),
                old: None,
                new: p5::BindingTarget::Source(source),
                cause: p5::BindingCause::Startup,
                parent_hint: None,
                evidence: p5::BindingEvidence {
                    hook_event: Some("SessionStart".into()),
                    received_at: now,
                },
                committed_at: now,
            };
            let log = p5::log_path(channel).unwrap().unwrap();
            std::fs::create_dir_all(log.parent().unwrap()).unwrap();
            std::fs::write(log, format!("{}\n", serde_json::to_string(&event).unwrap())).unwrap();
            host
        }

        fn assert_ends(&self, expected: &[&str]) {
            let root = crate::config::runtime_root().unwrap();
            let ends =
                crate::services::tui_o::store::clear_end::read(&root, self.channel.get()).unwrap();
            assert_eq!(
                ends.iter()
                    .map(|end| end.basis.as_str())
                    .collect::<Vec<_>>(),
                expected
            );
            for end in ends {
                assert_eq!(end.execution_nonce, herdr::EXECUTION);
                assert_eq!(end.source.session_id, SELECTOR);
            }
        }

        /// The selector the provider-session route hands a turn whose clear flag is gone.
        async fn selected(&self) -> Option<String> {
            let load = crate::db::dispatched_sessions::load_provider_session_ids_pg;
            let ids = load(&self.pool, &self.key, None).await.unwrap().unwrap();
            let select = crate::services::dispatched_sessions::selected_provider_resume_selector_for_provider;
            select(None, &ids).map(str::to_owned)
        }

        async fn clear(&self) -> ClearReport {
            let http = Arc::new(poise::serenity_prelude::Http::new(""));
            let clear = super::super::super::clear_channel_session_state;
            let provider = ProviderKind::Claude;
            clear(&http, &self.shared, &provider, self.channel, "!clear")
                .await
                .expect("a clear always commits")
        }

        /// Takes the one-shot clear flag as an intake does, handing back whether it was set.
        async fn take_clear_flag(&self) -> bool {
            let mut core = self.shared.core.lock().await;
            let session = core
                .sessions
                .get_mut(&self.channel)
                .expect("mapped channel");
            std::mem::take(&mut session.cleared)
        }

        async fn record(
            &self,
        ) -> (
            i64,
            crate::db::dispatched_sessions::hosted_execution::HostedExecution,
        ) {
            match load_hosted_execution_pg(&self.pool, HostedLookupKey::SessionKey(&self.key)).await
            {
                HostedLookup::Found(row) => match row.record.clone() {
                    HostedRecord::Known(record) => (row.session_id(), *record),
                    other => panic!("{other:?}"),
                },
                other => panic!("{other:?}"),
            }
        }

        async fn done(self) {
            self.pool.close().await;
            self.db.drop().await;
        }
    }

    fn retired() -> Option<(herdr::HostedState, String)> {
        Some((herdr::HostedState::Retired, herdr::EXECUTION.to_string()))
    }

    // The clear of a live execution terminates it; a later input that lost the clear flag to a
    // requeue still finds no selector to resume, so the cleared reply holds.
    #[test]
    fn live_clear_forgets_the_retired_selector_pg() {
        let path = concat!(
            module_path!(),
            "::live_clear_forgets_the_retired_selector_pg"
        );
        if !herdr::in_child(path, LIVE) {
            return;
        }
        let rig = herdr::P11TerminationRig::boot(LIVE);
        runtime(&rig).block_on(async {
            let _root = crate::config::TestRuntimeRootGuard::new();
            let seeded = seeded(&rig, LIVE, herdr::HostedState::Bound).await;

            let report = seeded.clear().await;

            let cleared = format!("{SESSION_CLEARED_RESPONSE}\n대기 메시지 0건을 비웠어요.");
            assert_eq!(report.reply(), cleared, "{report:?}");
            assert_eq!(herdr::row(&seeded.pool, &seeded.key).await, retired());
            assert!(seeded.take_clear_flag().await, "the clear set its flag");
            assert_eq!(seeded.selected().await, None, "the next input starts fresh");
            seeded.done().await;
        });
    }

    // A retired execution whose selector the database refuses to forget keeps it, and the reply
    // neither says the session was cleared nor claims a retry it never made.
    #[test]
    fn live_clear_whose_selector_write_fails_says_so_pg() {
        let path = concat!(
            module_path!(),
            "::live_clear_whose_selector_write_fails_says_so_pg"
        );
        if !herdr::in_child(path, KEPT) {
            return;
        }
        let rig = herdr::P11TerminationRig::boot(KEPT);
        runtime(&rig).block_on(async {
            let _root = crate::config::TestRuntimeRootGuard::new();
            let seeded = seeded(&rig, KEPT, herdr::HostedState::Bound).await;
            for refuse in [
                "CREATE FUNCTION refuse_selector_clear() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'selector clear refused'; END $$",
                "CREATE TRIGGER refuse_selector_clear BEFORE UPDATE ON sessions FOR EACH ROW WHEN (OLD.hosted_execution->>'state' = 'retired' AND NEW.hosted_execution->>'state' = 'retired' AND OLD.claude_session_id IS NOT NULL AND NEW.claude_session_id IS NULL) EXECUTE FUNCTION refuse_selector_clear()",
            ] {
                sqlx::query(refuse).execute(&seeded.pool).await.unwrap();
            }

            let report = seeded.clear().await;

            let reply = report.reply();
            assert_eq!(herdr::row(&seeded.pool, &seeded.key).await, retired());
            assert_eq!(seeded.selected().await.as_deref(), Some(SELECTOR));
            assert_eq!(report.failed, ["session_selector"], "{report:?}");
            assert!(!reply.contains(SESSION_CLEARED_RESPONSE), "{reply}");
            assert!(!reply.contains("재시도"), "{reply}");
            seeded.done().await;
        });
    }

    // A replaced root's clear retires the execution without a close and forgets its selector.
    #[test]
    fn replaced_root_clear_forgets_the_retired_selector_pg() {
        let path = concat!(
            module_path!(),
            "::replaced_root_clear_forgets_the_retired_selector_pg"
        );
        if !herdr::in_child(path, REPLACED) {
            return;
        }
        let rig = herdr::P11TerminationRig::boot(REPLACED);
        runtime(&rig).block_on(async {
            let _root = crate::config::TestRuntimeRootGuard::new();
            let seeded = seeded(&rig, REPLACED, herdr::HostedState::Bound).await;
            let _host = seeded.bind_source().await;
            seeded
                .shared
                .core
                .lock()
                .await
                .sessions
                .get_mut(&seeded.channel)
                .unwrap()
                .session_id = Some("stale-memory-selector".into());
            rig.restore_shell();

            let report = seeded.clear().await;

            let cleared = format!("{SESSION_CLEARED_RESPONSE}\n대기 메시지 0건을 비웠어요.");
            assert_eq!(report.reply(), cleared, "{report:?}");
            seeded.assert_ends(&["confirmed_clear"]);
            assert!(rig.writes().is_empty(), "the restored shell is not closed");
            assert_eq!(herdr::row(&seeded.pool, &seeded.key).await, retired());
            assert!(seeded.take_clear_flag().await, "the clear set its flag");
            assert_eq!(seeded.selected().await, None, "the next input starts fresh");
            let (_, boundary) =
                crate::db::session_transcripts::fetch_recent_channel_prompt_context(
                    &seeded.pool,
                    &seeded.channel.get().to_string(),
                    3,
                )
                .await
                .unwrap();
            assert_eq!(
                boundary.unwrap().previous_session.unwrap().session_id,
                SELECTOR
            );
            assert!(!report.reply().contains(SELECTOR));
            seeded.done().await;
        });
    }

    // The conversation resets even when the old execution is still admitted and cleanup is held.
    #[test]
    fn held_clear_keeps_the_selector_and_says_so_pg() {
        let path = concat!(
            module_path!(),
            "::held_clear_keeps_the_selector_and_says_so_pg"
        );
        if !herdr::in_child(path, HELD) {
            return;
        }
        let rig = herdr::P11TerminationRig::boot(HELD);
        runtime(&rig).block_on(async {
            let _root = crate::config::TestRuntimeRootGuard::new();
            let seeded = seeded(&rig, HELD, herdr::HostedState::Retired).await;
            let _host = seeded.bind_source().await;
            let (_, record) = seeded.record().await;
            crate::services::tui_prompt_dedupe::admit_herdr_execution(
                &record.owner.logical_key,
                &record.execution_nonce,
            );

            let actor = poise::serenity_prelude::UserId::new(42);
            let data = crate::services::discord::Data {
                shared: seeded.shared.clone(),
                token: "clear-audit-test".into(),
                provider: ProviderKind::Claude,
            };
            let http = Arc::new(poise::serenity_prelude::Http::new(""));
            let command = super::super::super::clear_audit::ClearCommand::Text;
            let reply = command
                .run(&http, &data.shared, &data.provider, seeded.channel, actor)
                .await
                .unwrap()
                .reply();

            assert!(
                reply.starts_with(
                    "대화는 초기화했어요.\n대기 메시지 0건을 비웠어요.\n이전 Herdr 실행"
                ),
                "{reply}"
            );
            assert!(!reply.contains("Herdr execution is admitted"), "{reply}");
            assert!(reply.contains("/clear"), "{reply}");
            seeded.assert_ends(&[]);
            let rows: Vec<(String, String, String, serde_json::Value)> = sqlx::query_as(
                "SELECT entity_type, entity_id, actor, detail
                 FROM audit_logs WHERE action = 'reset'",
            )
            .fetch_all(&seeded.pool)
            .await
            .unwrap();
            assert_eq!(
                rows,
                [(
                    "session".into(),
                    seeded.key.clone(),
                    actor.get().to_string(),
                    serde_json::json!({
                        "channel_id": seeded.channel.get().to_string(),
                        "command": "!clear",
                        "outcome": "partial",
                    }),
                )],
            );
            assert!(
                seeded.take_clear_flag().await,
                "a held clear resets provider memory"
            );
            assert_eq!(seeded.selected().await, None);
            assert!(
                crate::db::dispatched_sessions::provider_resume_fence::load_by_resolved_key_pg(
                    &seeded.pool,
                    &seeded.key,
                )
                .await
                .unwrap()
                .is_some()
            );

            // Held clear finish must stay non-blocking and keep session/partial while sessions is locked.
            let HostedLookup::Found(obs) =
                load_hosted_execution_pg(&seeded.pool, HostedLookupKey::SessionKey(&seeded.key))
                    .await
            else {
                panic!("expected hosted observation for held session");
            };
            assert_eq!(obs.session_key(), Some(seeded.key.as_str()));
            let locker = crate::db::postgres::connect_test_pool(
                &seeded.db.database_url,
                "held clear sessions lock",
            )
            .await
            .unwrap();
            let mut lock_tx = locker.begin().await.unwrap();
            sqlx::query("LOCK TABLE sessions IN ACCESS EXCLUSIVE MODE")
                .execute(&mut *lock_tx)
                .await
                .unwrap();
            let mut held_report = ClearReport::default();
            held_report.execution =
                Some(ExecutionCleanup::Held("Herdr execution is admitted".into()));
            let mut locked_audit = super::super::super::clear_audit::ClearAudit::new(
                &seeded.pool,
                seeded.channel,
                actor,
                "!clear",
            );
            crate::test_support::wait::await_within(
                async {
                    locked_audit
                        .checkpoint_hosted(obs.session_id(), obs.session_key())
                        .await;
                    locked_audit.finish(&held_report).await;
                },
                std::time::Duration::from_secs(2),
            )
            .await;
            lock_tx.rollback().await.unwrap();
            locker.close().await;
            let after_locked: Vec<(String, String, String, serde_json::Value)> = sqlx::query_as(
                "SELECT entity_type, entity_id, actor, detail
                 FROM audit_logs WHERE action = 'reset' ORDER BY id",
            )
            .fetch_all(&seeded.pool)
            .await
            .unwrap();
            assert_eq!(after_locked.len(), 2);
            assert_eq!(
                after_locked[1],
                (
                    "session".into(),
                    seeded.key.clone(),
                    actor.get().to_string(),
                    serde_json::json!({
                        "channel_id": seeded.channel.get().to_string(),
                        "command": "!clear",
                        "outcome": "partial",
                    }),
                ),
            );
            crate::services::tui_prompt_dedupe::release_herdr_execution(
                &record.owner.logical_key,
                &record.execution_nonce,
            );
            let marker = crate::services::session_host::session_temp_path(
                &record.owner.logical_key,
                crate::services::tmux_common::TMUX_RUNTIME_KIND_TEMP_EXT,
            );
            std::fs::write(&marker, "codex_tui").unwrap();
            let pending = seeded.clear().await;
            assert!(
                matches!(pending.execution, Some(ExecutionCleanup::Pending(_))),
                "{pending:?}"
            );
            seeded.assert_ends(&[]);
            std::fs::remove_file(marker).unwrap();
            let recovered = seeded.clear().await;
            assert_eq!(recovered.execution, Some(ExecutionCleanup::Retired));
            seeded.assert_ends(&["confirmed_clear"]);
            seeded.done().await;
        });
    }

    #[test]
    fn general_clear_fences_legacy_missing_unknown_and_failed_boundary_pg() {
        let path = concat!(
            module_path!(),
            "::general_clear_fences_legacy_missing_unknown_and_failed_boundary_pg"
        );
        if !herdr::in_child(path, GENERAL) {
            return;
        }
        let rig = herdr::P11TerminationRig::boot(GENERAL);
        runtime(&rig).block_on(async {
            for case in ["legacy", "missing", "unknown", "boundary_failure"] {
                let _root = crate::config::TestRuntimeRootGuard::new();
                let _tmux = gate::ScriptedTmux::install();
                let seeded = seeded(&rig, GENERAL, herdr::HostedState::Bound).await;
                if case == "missing" {
                    sqlx::query("DELETE FROM sessions WHERE session_key = $1")
                        .bind(&seeded.key).execute(&seeded.pool).await.unwrap();
                } else {
                    let raw = (case == "unknown").then(|| serde_json::json!({"schema":99}));
                    sqlx::query("UPDATE sessions SET hosted_execution = $2 WHERE session_key = $1")
                        .bind(&seeded.key).bind(raw).execute(&seeded.pool).await.unwrap();
                }
                if case == "boundary_failure" {
                    for statement in [
                        "CREATE FUNCTION refuse_boundary() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'boundary refused'; END $$",
                        "CREATE TRIGGER refuse_boundary BEFORE INSERT OR UPDATE ON channel_session_clear_boundaries FOR EACH ROW EXECUTE FUNCTION refuse_boundary()",
                    ] {
                        sqlx::query(statement).execute(&seeded.pool).await.unwrap();
                    }
                }
                let report = seeded.clear().await;
                assert!(report.conversation_reset, "{case}: {report:?}");
                assert!(crate::db::dispatched_sessions::provider_resume_fence::load_by_resolved_key_pg(
                    &seeded.pool, &seeded.key,
                ).await.unwrap().is_some(), "{case}");
                assert!(seeded.take_clear_flag().await, "{case}");
                if case == "boundary_failure" {
                    assert!(report.failed.contains(&"pg_boundary"), "{report:?}");
                }
                seeded.done().await;
            }
        });
    }

    // Only the exact retired record clears: another nonce or owner, or a row not retired, keeps the
    // selector and the clear reports it as not landed.
    #[test]
    fn retired_selector_clear_requires_the_exact_retired_record_pg() {
        let path = concat!(
            module_path!(),
            "::retired_selector_clear_requires_the_exact_retired_record_pg"
        );
        if !herdr::in_child(path, EXACT) {
            return;
        }
        let rig = herdr::P11TerminationRig::boot(EXACT);
        runtime(&rig).block_on(async {
            let _root = crate::config::TestRuntimeRootGuard::new();
            let seeded = seeded(&rig, EXACT, herdr::HostedState::Retired).await;
            let (id, record) = seeded.record().await;
            sqlx::query("UPDATE sessions SET status = 'turn_active', active_dispatch_id = 'k06-clear-retired', tokens = 70 WHERE id = $1")
                .bind(id).execute(&seeded.pool).await.unwrap();
            sqlx::query(
                "ALTER TABLE sessions ADD CONSTRAINT fixture_atomic_retired_clear CHECK (
                    hosted_execution->>'state' IS DISTINCT FROM 'retired' OR claude_session_id IS NOT NULL
                    OR (status = 'disconnected' AND active_dispatch_id IS NULL AND tokens = 0)
                 )",
            )
            .execute(&seeded.pool).await.unwrap();
            let mut other_nonce = record.clone();
            other_nonce.execution_nonce = "another-execution".into();
            let mut other_owner = record.clone();
            other_owner.owner.logical_key = "AgentDesk-claude-another".into();
            for other in [&other_nonce, &other_owner] {
                let cleared = clear_retired_selector_pg(&seeded.pool, id, other).await;
                assert_eq!(cleared, Ok(false), "{other:?}");
                let mut report = ClearReport::default();
                super::super::super::clear_teardown::note_retired_selector(cleared, &mut report);
                assert_eq!(report.failed, ["session_selector"]);
                assert_eq!(seeded.selected().await.as_deref(), Some(SELECTOR));
            }
            sqlx::query("UPDATE sessions SET hosted_execution = jsonb_set(hosted_execution, '{state}', '\"bound\"') WHERE id = $1")
                .bind(id).execute(&seeded.pool).await.unwrap();
            let live = clear_retired_selector_pg(&seeded.pool, id, &record).await;
            assert_eq!(live, Ok(false), "a live execution keeps its selector");
            assert_eq!(seeded.selected().await.as_deref(), Some(SELECTOR));
            sqlx::query("UPDATE sessions SET hosted_execution = jsonb_set(hosted_execution, '{state}', '\"retired\"') WHERE id = $1")
                .bind(id).execute(&seeded.pool).await.unwrap();

            let exact = clear_retired_selector_pg(&seeded.pool, id, &record).await;

            assert_eq!(exact, Ok(true));
            let mut report = ClearReport::default();
            super::super::super::clear_teardown::note_retired_selector(exact, &mut report);
            assert!(report.failed.is_empty());
            assert_eq!(seeded.selected().await, None);
            let state: (String, Option<String>, i64) = sqlx::query_as(
                "SELECT status, active_dispatch_id, tokens FROM sessions WHERE id = $1",
            ).bind(id).fetch_one(&seeded.pool).await.unwrap();
            assert_eq!(state, ("disconnected".into(), None, 0));
            seeded.done().await;
        });
    }

    fn start_clear(seeded: &Seeded) -> tokio::task::JoinHandle<ClearReport> {
        let (shared, channel) = (seeded.shared.clone(), seeded.channel);
        tokio::spawn(async move {
            let http = Arc::new(poise::serenity_prelude::Http::new(""));
            super::super::super::clear_channel_session_state(
                &http,
                &shared,
                &ProviderKind::Claude,
                channel,
                "!clear",
            )
            .await
            .unwrap()
        })
    }

    async fn wait_for_clear_epoch(
        record: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
        clear: &tokio::task::JoinHandle<ClearReport>,
    ) {
        use crate::services::herdr_launch::clear_epoch::Launching;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                match Launching::for_launch(&record.owner) {
                    Err(_) => break,
                    Ok(probe) => drop(probe),
                }
                assert!(
                    !clear.is_finished(),
                    "clear completed before fencing the registered startup"
                );
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("clear must publish its epoch before teardown");
    }

    #[test]
    fn authorized_submit_is_terminated_before_clear_returns_pg() {
        const CHANNEL: u64 = 5_340_226;
        let path = concat!(
            module_path!(),
            "::authorized_submit_is_terminated_before_clear_returns_pg"
        );
        if !herdr::in_child(path, CHANNEL) {
            return;
        }
        let rig = herdr::P11TerminationRig::boot(CHANNEL);
        runtime(&rig).block_on(async {
            let _root = crate::config::TestRuntimeRootGuard::new();
            let seeded = seeded(&rig, CHANNEL, herdr::HostedState::Bound).await;
            let (_, record) = seeded.record().await;
            let startup =
                crate::services::herdr_launch::clear_epoch::Launching::for_launch(&record.owner)
                    .unwrap();
            let scope = startup.scope_for_test();
            let permit = scope.effect_permit_for_test().unwrap();
            crate::services::tui_prompt_dedupe::admit_herdr_execution(
                &record.owner.logical_key,
                &record.execution_nonce,
            );
            let target = crate::services::session_host::herdr_endpoints()
                .target(&record)
                .unwrap();
            target
                .pin(crate::services::session_host::HerdrMutation::Input)
                .unwrap();
            let clear = start_clear(&seeded);
            wait_for_clear_epoch(&record, &clear).await;
            assert!(
                !clear.is_finished(),
                "clear cannot complete while startup owns a possible effect"
            );
            assert_eq!(
                herdr::row(&seeded.pool, &seeded.key).await,
                Some((herdr::HostedState::Bound, herdr::EXECUTION.to_owned()))
            );
            assert_eq!(
                target
                    .send_keys_for_test(&[crate::services::session_host::HostKey::Enter])
                    .unwrap(),
                crate::services::session_host::HostMutation::Confirmed
            );
            assert!(
                !clear.is_finished(),
                "an issued grant stays live through physical I/O"
            );
            let end_check = rig.pause_end_check();
            drop(permit);
            scope.finish_start_for_test();
            drop(scope);
            drop(startup);
            tokio::time::timeout(std::time::Duration::from_secs(10), end_check.arrived)
                .await
                .expect("the exact end must reach its provider-exit check")
                .unwrap();
            assert!(
                !clear.is_finished(),
                "clear waits for provider-exit confirmation"
            );
            let writes = rig.writes();
            assert_eq!(writes.len(), 2, "one permitted submit and one exact end");
            assert_eq!(writes[0].0, "pane.send_keys");
            assert_eq!(
                writes[0].1, writes[1].1,
                "both effects target the same pane"
            );
            end_check.release.send(()).unwrap();
            let report = tokio::time::timeout(std::time::Duration::from_secs(10), clear)
                .await
                .unwrap()
                .unwrap();
            assert!(!report.end_unconfirmed, "{report:?}");
            assert_eq!(herdr::row(&seeded.pool, &seeded.key).await, retired());
            assert_eq!(seeded.selected().await, None);
            assert_eq!(
                rig.writes(),
                writes,
                "confirmation sends no additional effects"
            );
            seeded.done().await;
        });
    }

    #[test]
    fn clear_startup_overlap_stays_sticky_after_submit_returns_pg() {
        const CHANNEL: u64 = 5_340_227;
        let path = concat!(
            module_path!(),
            "::clear_startup_overlap_stays_sticky_after_submit_returns_pg"
        );
        if !herdr::in_child(path, CHANNEL) {
            return;
        }
        let rig = herdr::P11TerminationRig::boot(CHANNEL);
        runtime(&rig).block_on(async {
            let _root = crate::config::TestRuntimeRootGuard::new();
            let seeded = seeded(&rig, CHANNEL, herdr::HostedState::Retired).await;
            let _host = seeded.bind_source().await;
            let (_, record) = seeded.record().await;
            crate::services::tui_prompt_dedupe::admit_herdr_execution(
                &record.owner.logical_key,
                &record.execution_nonce,
            );
            let startup =
                crate::services::herdr_launch::clear_epoch::Launching::for_launch(&record.owner)
                    .unwrap();
            let transition = seeded
                .shared
                .session_transition_locks
                .lock(seeded.channel)
                .lock_owned()
                .await;
            let contender = async {
                while crate::services::herdr_launch::clear_epoch::Launching::for_launch(
                    &record.owner,
                )
                .is_ok()
                {
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                }
                drop(startup);
                drop(transition);
                let _guard = seeded
                    .shared
                    .session_transition_locks
                    .lock(seeded.channel)
                    .lock_owned()
                    .await;
                tokio::task::yield_now().await;
            };
            let report = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                let (report, ()) = tokio::join!(biased; seeded.clear(), contender);
                report
            })
            .await
            .unwrap();
            seeded.assert_ends(&["confirmed_clear"]);
            assert!(
                seeded.take_clear_flag().await,
                "a launching clear must use the ordinary clear: {report:?}"
            );
            assert!(
                matches!(&report.execution, Some(ExecutionCleanup::Retired)),
                "{report:?}"
            );
            assert_eq!(
                seeded.selected().await,
                None,
                "drained startup must not restore the Held exception"
            );
            seeded.done().await;
        });
    }
}

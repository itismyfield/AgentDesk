use super::*;
use crate::services::turn_orchestrator::{QueuePersistenceContext, v2_queue};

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
    discard_waiting(&shared, &provider, channel, &mut report).await;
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

mod retired_selector {
    use super::*;
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, HostedRecord, load_hosted_execution_pg,
    };
    use crate::services::discord::commands::SESSION_CLEARED_RESPONSE;
    use crate::services::discord::host_defer_gate::tests as gate;
    use crate::services::discord::krx_session_host_test_host::hosted_termination_rig as hosted;

    const SELECTOR: &str = "pre-clear-sid";
    const LIVE: u64 = 5_340_221;
    const HELD: u64 = 5_340_223;
    const KEPT: u64 = 5_340_225;
    const GENERAL: u64 = 5_340_226;

    fn runtime(rig: &hosted::P11TerminationRig) -> tokio::runtime::Runtime {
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
        _switches: hosted::LiveSwitches,
    }

    async fn seeded(
        rig: &hosted::P11TerminationRig,
        channel: u64,
        state: hosted::HostedState,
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
        let identity = (shared.token_hash.as_str(), key.as_str());
        let record = rig.record_as(identity, state, "claude");
        let launch = hosted::claude_launch(&record, SELECTOR);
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
            let (_, record) = self.record().await;
            let host = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
                "AGENTDESK_INSTANCE_ID",
                std::ffi::OsStr::new(&record.owner.owner_node),
            );
            let path = crate::config::runtime_root()
                .unwrap()
                .join("transcript.jsonl");
            std::fs::write(&path, "{}\n").unwrap();
            hosted::bind_claude_source(&record, SELECTOR, &path);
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
                assert_eq!(end.execution_nonce, hosted::EXECUTION);
                assert_eq!(end.source.session_id, SELECTOR);
            }
        }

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

    fn retired() -> Option<(hosted::HostedState, String)> {
        Some((hosted::HostedState::Retired, hosted::EXECUTION.to_string()))
    }

    #[test]
    fn live_clear_forgets_the_retired_selector_pg() {
        let path = concat!(
            module_path!(),
            "::live_clear_forgets_the_retired_selector_pg"
        );
        if !hosted::in_child(path, LIVE) {
            return;
        }
        let rig = hosted::P11TerminationRig::boot(LIVE);
        runtime(&rig).block_on(async {
            let _root = crate::config::TestRuntimeRootGuard::new();
            let seeded = seeded(&rig, LIVE, hosted::HostedState::Bound).await;

            let report = seeded.clear().await;

            assert_eq!(report.reply(), SESSION_CLEARED_RESPONSE, "{report:?}");
            assert_eq!(hosted::row(&seeded.pool, &seeded.key).await, retired());
            assert!(seeded.take_clear_flag().await, "the clear set its flag");
            assert_eq!(seeded.selected().await, None, "the next input starts fresh");
            seeded.done().await;
        });
    }

    #[test]
    fn live_clear_whose_selector_write_fails_says_so_pg() {
        let path = concat!(
            module_path!(),
            "::live_clear_whose_selector_write_fails_says_so_pg"
        );
        if !hosted::in_child(path, KEPT) {
            return;
        }
        let rig = hosted::P11TerminationRig::boot(KEPT);
        runtime(&rig).block_on(async {
            let _root = crate::config::TestRuntimeRootGuard::new();
            let seeded = seeded(&rig, KEPT, hosted::HostedState::Bound).await;
            for refuse in [
                "CREATE FUNCTION refuse_selector_clear() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'selector clear refused'; END $$",
                "CREATE TRIGGER refuse_selector_clear BEFORE UPDATE ON sessions FOR EACH ROW WHEN (OLD.hosted_execution->>'state' = 'retired' AND NEW.hosted_execution->>'state' = 'retired' AND OLD.claude_session_id IS NOT NULL AND NEW.claude_session_id IS NULL) EXECUTE FUNCTION refuse_selector_clear()",
            ] {
                sqlx::query(refuse).execute(&seeded.pool).await.unwrap();
            }

            let report = seeded.clear().await;

            let reply = report.reply();
            assert_eq!(hosted::row(&seeded.pool, &seeded.key).await, retired());
            assert_eq!(seeded.selected().await.as_deref(), Some(SELECTOR));
            assert_eq!(report.failed, ["session_selector"], "{report:?}");
            assert!(!reply.contains(SESSION_CLEARED_RESPONSE), "{reply}");
            assert!(!reply.contains("재시도"), "{reply}");
            seeded.done().await;
        });
    }

    #[test]
    fn held_clear_keeps_the_selector_and_says_so_pg() {
        let path = concat!(
            module_path!(),
            "::held_clear_keeps_the_selector_and_says_so_pg"
        );
        if !hosted::in_child(path, HELD) {
            return;
        }
        let rig = hosted::P11TerminationRig::boot(HELD);
        runtime(&rig).block_on(async {
            let _root = crate::config::TestRuntimeRootGuard::new();
            let seeded = seeded(&rig, HELD, hosted::HostedState::Retired).await;
            let _host = seeded.bind_source().await;
            let (_, record) = seeded.record().await;
            crate::services::tui_prompt_dedupe::admit_hosted_execution(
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
                reply.starts_with("대화는 초기화했어요.\n이전 실행"),
                "{reply}"
            );
            assert!(!reply.contains("Hosted execution is admitted"), "{reply}");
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
            held_report.execution = Some(ExecutionCleanup::Held(
                "Hosted execution is admitted".into(),
            ));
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
            crate::services::tui_prompt_dedupe::release_hosted_execution(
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
        if !hosted::in_child(path, GENERAL) {
            return;
        }
        let rig = hosted::P11TerminationRig::boot(GENERAL);
        runtime(&rig).block_on(async {
            for case in ["legacy", "missing", "unknown", "boundary_failure"] {
                let _root = crate::config::TestRuntimeRootGuard::new();
                let seeded = seeded(&rig, GENERAL, hosted::HostedState::Bound).await;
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
        use crate::services::hosted_launch::clear_epoch::Launching;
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
        if !hosted::in_child(path, CHANNEL) {
            return;
        }
        let rig = hosted::P11TerminationRig::boot(CHANNEL);
        runtime(&rig).block_on(async {
            let _root = crate::config::TestRuntimeRootGuard::new();
            let seeded = seeded(&rig, CHANNEL, hosted::HostedState::Bound).await;
            let (_, record) = seeded.record().await;
            let startup =
                crate::services::hosted_launch::clear_epoch::Launching::for_launch(&record.owner)
                    .unwrap();
            let scope = startup.scope_for_test();
            let permit = scope.effect_permit_for_test().unwrap();
            crate::services::tui_prompt_dedupe::admit_hosted_execution(
                &record.owner.logical_key,
                &record.execution_nonce,
            );
            let target =
                crate::services::session_host::registry::CoreExecution::of(&record).unwrap();
            let clear = start_clear(&seeded);
            wait_for_clear_epoch(&record, &clear).await;
            assert!(
                !clear.is_finished(),
                "clear cannot complete while startup owns a possible effect"
            );
            assert_eq!(
                hosted::row(&seeded.pool, &seeded.key).await,
                Some((hosted::HostedState::Bound, hosted::EXECUTION.to_owned()))
            );
            assert_eq!(
                target
                    .press(&[crate::services::session_host::HostKey::Enter])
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
            assert_eq!(writes[0].0, "terminal.keys");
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
            assert_eq!(hosted::row(&seeded.pool, &seeded.key).await, retired());
            assert_eq!(seeded.selected().await, None);
            assert_eq!(
                rig.writes(),
                writes,
                "confirmation sends no additional effects"
            );
            seeded.done().await;
        });
    }
}

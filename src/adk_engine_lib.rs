//! Engine crate built from the files in place; the parent re-exports each module under its old path.
#![recursion_limit = "256"]
#![deny(clippy::drop_non_drop)]
#![deny(clippy::await_holding_lock)]
#![deny(clippy::mistyped_literal_suffixes)]
#![deny(clippy::correctness)]
// The parent's crate-wide style/complexity debt list, carried with the modules it covered.
#![allow(
    clippy::assertions_on_constants,
    clippy::bind_instead_of_map,
    clippy::bool_assert_comparison,
    clippy::clone_on_copy,
    clippy::collapsible_if,
    clippy::collapsible_str_replace,
    clippy::derivable_impls,
    clippy::doc_lazy_continuation,
    clippy::doc_overindented_list_items,
    clippy::double_ended_iterator_last,
    clippy::empty_line_after_doc_comments,
    clippy::err_expect,
    clippy::explicit_auto_deref,
    clippy::explicit_counter_loop,
    clippy::field_reassign_with_default,
    clippy::filter_next,
    clippy::if_same_then_else,
    clippy::items_after_test_module,
    clippy::iter_cloned_collect,
    clippy::let_and_return,
    clippy::let_unit_value,
    clippy::manual_clamp,
    clippy::manual_contains,
    clippy::manual_inspect,
    clippy::manual_is_multiple_of,
    clippy::manual_map,
    clippy::manual_pattern_char_comparison,
    clippy::manual_range_contains,
    clippy::manual_range_patterns,
    clippy::manual_repeat_n,
    clippy::manual_str_repeat,
    clippy::manual_strip,
    clippy::manual_unwrap_or,
    clippy::manual_unwrap_or_default,
    clippy::map_identity,
    clippy::needless_as_bytes,
    clippy::needless_borrow,
    clippy::needless_borrows_for_generic_args,
    clippy::needless_lifetimes,
    clippy::needless_option_as_deref,
    clippy::needless_range_loop,
    clippy::needless_return,
    clippy::nonminimal_bool,
    clippy::obfuscated_if_else,
    clippy::option_as_ref_deref,
    clippy::print_literal,
    clippy::ptr_arg,
    clippy::question_mark,
    clippy::redundant_closure,
    clippy::redundant_guards,
    clippy::redundant_locals,
    clippy::redundant_pattern_matching,
    clippy::single_char_add_str,
    clippy::single_match,
    clippy::trim_split_whitespace,
    clippy::unnecessary_cast,
    clippy::unnecessary_filter_map,
    clippy::unnecessary_lazy_evaluations,
    clippy::unnecessary_map_or,
    clippy::unnecessary_sort_by,
    clippy::unnecessary_to_owned,
    clippy::unnecessary_unwrap,
    clippy::unusual_byte_groupings,
    clippy::useless_conversion,
    clippy::useless_format
)]

// Lower modules under the paths the engine sources name them by.
pub(crate) use adk_runtime::auto_queue_log;
pub(crate) use adk_runtime::config;
pub(crate) use adk_runtime::config_live_reload;
pub(crate) use adk_runtime::credential;
pub(crate) use adk_runtime::db;
pub(crate) use adk_runtime::domain;
pub(crate) use adk_runtime::error;
pub(crate) use adk_runtime::eventbus;
pub(crate) use adk_runtime::logging;
pub(crate) use adk_runtime::phase_gate;
pub(crate) use adk_runtime::pipeline;
pub(crate) use adk_runtime::runtime_layout;
pub(crate) use adk_runtime::utils;

#[macro_use]
mod enum_label_macros;

pub mod api_caller_observability;
pub mod app_state;
pub mod compat;
pub mod dispatch;
pub mod engine;
pub mod github;
pub mod kanban;
pub mod manual_intervention;
pub mod reconcile;
pub mod supervisor;
pub mod ui;

// The scoped `dead_code` allows below moved here from the parent's `mod` lines unchanged.
pub mod services {
    pub(crate) use adk_runtime::services::agent_protocol;
    pub(crate) use adk_runtime::services::agent_recovery;
    pub(crate) use adk_runtime::services::channel_roles;
    pub(crate) use adk_runtime::services::claude;
    pub(crate) use adk_runtime::services::claude_command;
    pub(crate) use adk_runtime::services::claude_tui;
    pub(crate) use adk_runtime::services::cluster;
    pub(crate) use adk_runtime::services::codex;
    pub(crate) use adk_runtime::services::codex_tui;
    pub(crate) use adk_runtime::services::dispatch_gate;
    pub(crate) use adk_runtime::services::git;
    pub(crate) use adk_runtime::services::legacy_body_census;
    pub(crate) use adk_runtime::services::memory;
    pub(crate) use adk_runtime::services::message_outbox;
    pub(crate) use adk_runtime::services::observability;
    pub(crate) use adk_runtime::services::pane_readiness;
    pub(crate) use adk_runtime::services::pipeline_override;
    pub(crate) use adk_runtime::services::pipeline_routes;
    pub(crate) use adk_runtime::services::platform;
    pub(crate) use adk_runtime::services::process;
    pub(crate) use adk_runtime::services::process_boot;
    pub(crate) use adk_runtime::services::provider;
    pub(crate) use adk_runtime::services::provider_auth_profile;
    pub(crate) use adk_runtime::services::provider_cli;
    pub(crate) use adk_runtime::services::resident_loops;
    pub(crate) use adk_runtime::services::session_backend;
    pub(crate) use adk_runtime::services::session_forwarding;
    pub(crate) use adk_runtime::services::session_host;
    pub(crate) use adk_runtime::services::session_identity_metadata;
    pub(crate) use adk_runtime::services::settings;
    pub(crate) use adk_runtime::services::stream_json_cli;
    pub(crate) use adk_runtime::services::task_completion_v1;
    pub(crate) use adk_runtime::services::termination_audit;
    pub(crate) use adk_runtime::services::tmux_common;
    pub(crate) use adk_runtime::services::tmux_diagnostics;
    pub(crate) use adk_runtime::services::tui_input;
    pub(crate) use adk_runtime::services::tui_o;
    pub(crate) use adk_runtime::services::tui_prompt_control;
    pub(crate) use adk_runtime::services::tui_prompt_dedupe;
    pub(crate) use adk_runtime::services::tui_turn_state;

    pub mod agent_channels;
    pub mod agents;
    pub mod api_friction;
    pub mod auto_queue;
    pub mod automation_candidate_contract;
    pub mod automation_candidate_materializer;
    pub mod campaign_execution;
    pub mod codex_tmux_wrapper;
    pub mod decision_gate;
    pub mod discord_config_audit;
    pub mod discord_dm_reply_store;
    pub mod dispatch_watchdog;
    pub mod dispatched_sessions;
    pub mod dispatches;
    pub mod dispatches_followup;
    pub mod escalation_cooldown;
    pub mod explicit_auth_route;
    pub mod github_issue_creation;
    pub mod hang_forensics;
    pub mod health_diagnostics;
    pub mod imsg_reply;
    pub mod issue_announcements;
    pub mod kakao;
    pub mod kakao_message;
    pub mod kanban;
    pub mod kanban_cards;
    pub mod maintenance;
    pub mod manual_steer;
    pub mod message_outbox_circuit_authority;
    #[cfg(test)]
    mod message_outbox_circuit_authority_tests;
    pub mod message_outbox_recovery;
    pub mod message_outbox_recovery_support;
    #[cfg(test)]
    mod message_outbox_recovery_tests;
    pub mod onboarding;
    #[allow(dead_code)]
    pub mod operator_connectors;
    #[allow(dead_code)]
    pub mod pr_summary;
    pub mod provider_error_transcript;
    pub mod provider_exec;
    pub mod queue;
    // Root restart-report tests read its invocation counter.
    #[cfg(any(test, feature = "test-support"))]
    pub mod recovery_defer;
    pub mod retrospectives;
    pub mod review_decision;
    pub mod routines;
    pub mod running_binary;
    pub mod runtime_registry;
    pub mod scheduled_messages;
    pub mod scheduling;
    pub mod session_activity;
    pub mod session_resume;
    pub mod session_selector_validity;
    pub mod slo;
    pub mod stale_turn_reconciler;
    pub mod tmux_turn_liveness;
    pub mod tmux_wrapper;
    pub mod tool_output_guard;
    pub mod turn_cancel_finalizer;
    pub mod turn_cancel_queue_guard;
    pub mod turn_lifecycle;
    pub mod turn_orchestrator;

    pub mod discord {
        pub(crate) use adk_runtime::services::discord::org_schema;
        pub(crate) use adk_runtime::services::discord::runtime_store;
        pub(crate) use adk_runtime::services::discord::session_transition;

        pub mod busy_followup_retry_store;
        pub mod inject_disposition;
        pub mod health {
            pub mod health_port;
            pub mod relay_state;
            pub mod state;
        }
        pub mod internal_api;
        pub mod recovery_known_ids;
        pub mod synthetic_headless_message_id;
        pub mod tmux_error_detect;
    }

    // Keep the original module paths for tests moved from the root binary.
    #[cfg(test)]
    #[path = "."]
    mod krx_config_tests {
        #[path = "../logging/auto_queue_tests.rs"]
        mod auto_queue_tests;
        #[path = "krx_config_tests/logging_filter_tests.rs"]
        mod logging_filter_tests;
        #[cfg(unix)]
        #[path = "krx_config_tests/tmux_readiness_tests.rs"]
        mod tmux_readiness_tests;
    }

    #[cfg(test)]
    #[path = "."]
    mod krx_db_b_tests {
        #[path = "krx_db_b_tests/auto_queue_dispatch_failure_tests.rs"]
        mod auto_queue_dispatch_failure_tests;
        #[path = "krx_db_b_tests/auto_queue_entries_tests.rs"]
        mod auto_queue_entries_tests;
        #[path = "../db/replay_disposition_tests/compatibility_tests.rs"]
        mod replay_disposition_compatibility;
        #[path = "../db/replay_disposition_tests/consumer_tests.rs"]
        mod replay_disposition_consumer;
        #[path = "../db/session_observability/background_ordering_pg_tests.rs"]
        mod session_observability_background_ordering_pg;
        #[path = "../db/status_check_migration_tests.rs"]
        mod status_check_migration;
    }

    #[cfg(test)]
    #[path = "."]
    mod krx_db_tests {
        #[path = "../db/auto_queue/phase_gates/reconcile_phase_gate_pg_tests.rs"]
        mod auto_queue_reconcile_phase_gate_pg;
        #[path = "krx_db_tests/dispatched_sessions_authority_tests.rs"]
        mod dispatched_sessions_authority_tests;
        #[path = "krx_db_tests/dispatches_outbox_delivery_tests.rs"]
        mod dispatches_outbox_delivery_tests;
        #[path = "../db/scheduled_messages/image_lifecycle_tests.rs"]
        mod scheduled_messages_image_lifecycle;
        #[path = "../db/server_campaigns/storage_tests.rs"]
        mod server_campaigns_storage;
    }

    #[cfg(all(test, unix))]
    #[path = "."]
    mod krx_db_unix_tests {
        #[path = "../db/turns/receipt_tests.rs"]
        mod turns_receipt;
    }
}

#[cfg(test)]
#[path = "."]
mod ke_engine_test_host {
    #[path = "engine/ops/exec_ops/exec_allowlist_tests.rs"]
    mod exec_allowlist_tests;
    /// A routine thread admitted only on its verified provider's mailbox.
    mod routine_provider_choice {
        use crate::db::postgres::test_support::TestPostgresDb;
        use crate::services::routines::agent_executor::*;
        use crate::services::routines::provider_choice::ProviderChoice;
        use crate::services::routines::runtime::RoutineRunOutcome;
        use crate::services::routines::store::RoutineStore;
        use crate::services::routines::store::{NewRoutine, RoutinePatch};
        use serde_json::json;
        use std::sync::Arc;

        /// Agents as (id, provider, primary, cc, cdx) channel columns.
        type Agent<'a> = (
            &'a str,
            &'a str,
            Option<&'a str>,
            Option<&'a str>,
            Option<&'a str>,
        );

        async fn setup(agents: &[Agent<'_>]) -> (TestPostgresDb, sqlx::PgPool, RoutineStore) {
            let db = TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            for (id, provider, primary, cc, cdx) in agents {
                sqlx::query(
                    "INSERT INTO agents(id,name,provider,discord_channel_id,discord_channel_cc,discord_channel_cdx)
                     VALUES ($1,$1,$2,$3,$4,$5)",
                )
                .bind(id)
                .bind(provider)
                .bind(primary)
                .bind(cc)
                .bind(cdx)
                .execute(&pool)
                .await
                .unwrap();
            }
            let store = RoutineStore::new_with_timezone_and_checkpoint_limit(
                Arc::new(pool.clone()),
                "UTC",
                262144,
            );
            (db, pool, store)
        }

        async fn attach(
            store: &RoutineStore,
            agent: &str,
            strategy: &str,
            choice: ProviderChoice,
        ) -> String {
            let routine = NewRoutine {
                agent_id: Some(agent.into()),
                fallback_agent_id: None,
                max_retries: Some(0),
                script_ref: format!("{strategy}.js"),
                name: strategy.into(),
                status: None,
                execution_strategy: strategy.into(),
                schedule: None,
                next_due_at: None,
                checkpoint: None,
                discord_thread_id: None,
                timeout_secs: Some(1),
            };
            let routine = store.attach_routine_with_choice(routine, None, 3, &choice, None);
            routine.await.unwrap().id
        }

        fn choice(provider: &str, model: Option<&str>) -> ProviderChoice {
            ProviderChoice {
                provider: Some(provider.into()),
                model: model.map(str::to_string),
            }
        }

        async fn start(
            executor: &RoutineAgentExecutor,
            store: &RoutineStore,
            id: &str,
        ) -> RoutineRunOutcome {
            let claimed = store.claim_run_now(id).await.unwrap().unwrap();
            let run = executor.start_agent_run(
                store,
                claimed,
                "work".into(),
                None,
                None,
                None,
                None,
                false,
            );
            run.await.unwrap()
        }

        use crate::services::discord::health::health_port::{
            HeadlessDmTurnStart, HeadlessTurnPort, HeadlessTurnReservationView, HeadlessTurnStart,
        };
        use crate::services::provider::{CancelToken, ProviderKind};
        use crate::services::routines::discord_port::{
            RoutineBotHttpPort, RoutineBotHttpResult, RoutineFailureAdmissionPort,
        };
        use crate::services::routines::session_control::{
            RoutineSessionController, RoutineTurnStop,
        };
        use crate::services::session_host::HostLiveness;
        use crate::services::turn_lifecycle::{
            ForceKillRow, TurnLifecycleStopResult, TurnLifecycleTarget,
        };
        use crate::services::turn_orchestrator::{
            ChannelMailboxRegistry, HeadlessTurnStartError, HeadlessTurnStartOutcome,
        };
        use futures::future::BoxFuture;
        use poise::serenity_prelude::{ChannelId, Http, HttpBuilder, MessageId, UserId};
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

        struct MailboxRuntime {
            http: Arc<Http>,
            claude: ChannelMailboxRegistry,
            codex: ChannelMailboxRegistry,
            antigravity: ChannelMailboxRegistry,
            reservations: AtomicU64,
            unregistered: std::sync::Mutex<Option<ProviderKind>>,
        }

        struct Reservation(u64, String);

        impl HeadlessTurnReservationView for Reservation {
            fn turn_id(&self) -> &str {
                &self.1
            }
        }

        impl HeadlessTurnPort for MailboxRuntime {
            type Reservation = Reservation;

            fn reserve_headless_agent_turn(&self, channel: ChannelId) -> Reservation {
                let message = self.reservations.fetch_add(1, Relaxed) + 1;
                Reservation(message, format!("discord:{channel}:{message}"))
            }

            fn start_reserved_headless_agent_turn_with_owner_channel<'a>(
                &'a self,
                start: HeadlessTurnStart,
                reservation: Reservation,
            ) -> BoxFuture<'a, Result<HeadlessTurnStartOutcome, HeadlessTurnStartError>>
            {
                Box::pin(async move {
                    let registry = match start.owner_provider {
                        ProviderKind::Antigravity => &self.antigravity,
                        ProviderKind::Claude => &self.claude,
                        ProviderKind::Codex => &self.codex,
                        provider => panic!("unexpected mailbox provider {provider:?}"),
                    };
                    assert!(
                        registry
                            .handle(start.turn_channel_id)
                            .try_start_turn(
                                Arc::new(CancelToken::new()),
                                UserId::new(1),
                                MessageId::new(reservation.0),
                            )
                            .await
                    );
                    Ok(HeadlessTurnStartOutcome::started(reservation.1, None))
                })
            }

            fn reserve_headless_agent_turn_in_dm<'a>(
                &'a self,
                _: ChannelId,
                _: u64,
                _: &'a ProviderKind,
            ) -> BoxFuture<'a, Result<(ChannelId, Reservation), HeadlessTurnStartError>>
            {
                panic!("thread routine must not reserve a DM")
            }

            fn start_reserved_headless_agent_turn_in_dm<'a>(
                &'a self,
                _: HeadlessDmTurnStart,
                _: Reservation,
            ) -> BoxFuture<'a, Result<HeadlessTurnStartOutcome, HeadlessTurnStartError>>
            {
                panic!("thread routine must not start a DM")
            }
        }

        impl RoutineLaunchRuntime for MailboxRuntime {
            fn provider_registered<'a>(
                &'a self,
                provider: &'a ProviderKind,
            ) -> BoxFuture<'a, bool> {
                let registered = self.unregistered.lock().unwrap().as_ref() != Some(provider);
                Box::pin(async move { registered })
            }
        }

        impl RoutineBotHttpPort for MailboxRuntime {
            fn resolve<'a>(&'a self, _: &'a str) -> BoxFuture<'a, RoutineBotHttpResult> {
                Box::pin(async { Ok(self.http.clone()) })
            }
        }

        impl RoutineFailureAdmissionPort for MailboxRuntime {
            fn admit<'a>(
                &'a self,
                _: &'a sqlx::PgPool,
                _: &'a ProviderKind,
                _: Option<u64>,
                _: &'a str,
                _: HostLiveness,
            ) -> BoxFuture<'a, bool> {
                panic!("start must not enter completion recovery")
            }
        }

        impl RoutineTurnStop for MailboxRuntime {
            fn force_kill<'a>(
                &'a self,
                _: &'a TurnLifecycleTarget,
                _: Option<ForceKillRow<'a>>,
                _: &'a str,
                _: &'static str,
            ) -> BoxFuture<'a, TurnLifecycleStopResult> {
                panic!("start must not stop a provider turn")
            }
        }

        #[tokio::test(flavor = "current_thread")]
        async fn routine_thread_mailbox_follows_verified_provider_pg() {
            use axum::{Json, Router, http::StatusCode, routing::get};

            let _root = crate::config::TestRuntimeRootGuard::new();
            let (db, pool, store) = setup(&[("pc", "claude", None, Some("7270"), None)]).await;
            sqlx::query(
                "UPDATE agents SET provider_channels = '{\"antigravity\":\"7271\"}' WHERE id = 'pc'",
            )
            .execute(&pool)
            .await
            .unwrap();

            let writes = Arc::new(AtomicU64::new(0));
            let posts = writes.clone();
            let app = Router::new()
                .route("/api/v10/channels/{thread}", get(|axum::extract::Path(thread): axum::extract::Path<String>| async move {
                    Json(json!({"id": thread, "type": 11, "guild_id": "1", "parent_id": "7271",
                        "name": "routine", "thread_metadata": {"archived": false, "auto_archive_duration": 1440,
                        "archive_timestamp": "2026-12-08T00:00:00Z", "locked": false}}))
                }))
                .fallback(move || async move {
                    posts.fetch_add(1, Relaxed);
                    StatusCode::BAD_REQUEST
                });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let runtime = Arc::new(MailboxRuntime {
                http: Arc::new(
                    HttpBuilder::new("test-token")
                        .proxy(format!("http://{address}"))
                        .ratelimiter_disabled(true)
                        .build(),
                ),
                claude: ChannelMailboxRegistry::default(),
                codex: ChannelMailboxRegistry::default(),
                antigravity: ChannelMailboxRegistry::default(),
                reservations: AtomicU64::new(0),
                unregistered: Default::default(),
            });
            let pool = Arc::new(pool);
            let executor = RoutineAgentExecutor::new(
                pool.clone(),
                Some(runtime.clone()),
                RoutineAgentPorts {
                    bot_http: Some(runtime.clone()),
                    failure_admission: runtime.clone(),
                    owner_input: None,
                    process: None,
                    session_controller: RoutineSessionController::new(
                        pool.clone(),
                        runtime.clone(),
                    ),
                },
                60,
            )
            .with_headless_fresh_agents(true);

            for (provider, thread) in [
                (ProviderChoice::default(), 7272),
                (choice("claude", None), 7273),
            ] {
                let thread_text = thread.to_string();
                let id = attach(
                    &store,
                    "pc",
                    if thread == 7272 {
                        "fresh"
                    } else {
                        "persistent"
                    },
                    provider.clone(),
                )
                .await;
                store
                    .patch_routine(
                        &id,
                        RoutinePatch {
                            discord_thread_id: Some(Some(thread_text.clone())),
                            max_retries: Some(2),
                            ..RoutinePatch::default()
                        },
                    )
                    .await
                    .unwrap()
                    .unwrap();

                let before = runtime.reservations.load(Relaxed);
                let outcome = start(&executor, &store, &id).await;
                let run = store.list_runs(&id, 1).await.unwrap().pop().unwrap();
                assert_eq!(run.id, outcome.run_id);
                let channel = ChannelId::new(thread);
                assert!(
                    runtime.claude.peek(channel).is_none(),
                    "Claude mailbox received an Antigravity thread routine: {outcome:?}"
                );
                if provider.provider.is_none() {
                    assert_eq!(outcome.status, "running", "{outcome:?}");
                    let admitted = runtime.antigravity.peek(channel).unwrap().snapshot().await;
                    assert!(admitted.active_user_message_id.is_some());
                    let result = run.result_json.unwrap();
                    assert_eq!(result["provider"], "antigravity");
                    assert_eq!(result["parent_channel_id"], "7271");
                    assert_eq!(result["execution_mode"], "tmux");
                    assert_eq!(runtime.reservations.load(Relaxed), before + 1);
                } else {
                    assert_eq!(run.status, "failed", "{outcome:?}");
                    assert!(run.error.unwrap().contains("provider mismatch"));
                    assert!(run.turn_id.is_none());
                    assert!(runtime.antigravity.peek(channel).is_none());
                    assert_eq!(runtime.reservations.load(Relaxed), before);
                }
            }

            assert_eq!(writes.load(Relaxed), 0);
            let notices: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM message_outbox WHERE source = 'retained_input_notice'",
            )
            .fetch_one(&*pool)
            .await
            .unwrap();
            assert_eq!(notices, 0);
            server.abort();
            pool.close().await;
            db.drop().await;
        }

        /// A thread the primary bot cannot read, or one under a parent the agent never
        /// registered, may belong to the agent's other provider: the run fails before its key.
        #[tokio::test(flavor = "current_thread")]
        async fn an_unproven_thread_owner_is_never_replaced_on_another_provider_pg() {
            use axum::{Json, Router, http::StatusCode, response::IntoResponse, routing::get};

            let _root = crate::config::TestRuntimeRootGuard::new();
            let (db, pool, store) = setup(&[("pc", "claude", None, Some("7270"), None)]).await;
            sqlx::query(
                "UPDATE agents SET provider_channels = '{\"antigravity\":\"7271\"}' WHERE id = 'pc'",
            )
            .execute(&pool)
            .await
            .unwrap();

            let writes = Arc::new(AtomicU64::new(0));
            let posts = writes.clone();
            let app = Router::new()
                .route("/api/v10/channels/{thread}", get(|axum::extract::Path(thread): axum::extract::Path<String>| async move {
                    if thread == "7274" {
                        let body = json!({"message": "Missing Access", "code": 50001});
                        return (StatusCode::FORBIDDEN, Json(body)).into_response();
                    }
                    Json(json!({"id": thread, "type": 12, "guild_id": "1", "parent_id": "7279",
                        "name": "routine", "thread_metadata": {"archived": false, "auto_archive_duration": 1440,
                        "archive_timestamp": "2026-12-08T00:00:00Z", "locked": false}})).into_response()
                }))
                .fallback(move || async move {
                    posts.fetch_add(1, Relaxed);
                    StatusCode::BAD_REQUEST
                });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let runtime = Arc::new(MailboxRuntime {
                http: Arc::new(
                    HttpBuilder::new("test-token")
                        .proxy(format!("http://{address}"))
                        .ratelimiter_disabled(true)
                        .build(),
                ),
                claude: ChannelMailboxRegistry::default(),
                codex: ChannelMailboxRegistry::default(),
                antigravity: ChannelMailboxRegistry::default(),
                reservations: AtomicU64::new(0),
                unregistered: Default::default(),
            });
            let pool = Arc::new(pool);
            let executor = RoutineAgentExecutor::new(
                pool.clone(),
                Some(runtime.clone()),
                RoutineAgentPorts {
                    bot_http: Some(runtime.clone()),
                    failure_admission: runtime.clone(),
                    owner_input: None,
                    process: None,
                    session_controller: RoutineSessionController::new(
                        pool.clone(),
                        runtime.clone(),
                    ),
                },
                60,
            )
            .with_headless_fresh_agents(true);

            for (thread, reason) in [
                (7274, "fetch saved routine thread 7274"),
                (7275, "does not own"),
            ] {
                let thread_text = thread.to_string();
                let id = attach(&store, "pc", "persistent", ProviderChoice::default()).await;
                store
                    .patch_routine(
                        &id,
                        RoutinePatch {
                            discord_thread_id: Some(Some(thread_text.clone())),
                            max_retries: Some(2),
                            ..RoutinePatch::default()
                        },
                    )
                    .await
                    .unwrap()
                    .unwrap();

                let outcome = start(&executor, &store, &id).await;
                let run = store.list_runs(&id, 1).await.unwrap().pop().unwrap();
                assert_eq!(run.status, "failed", "{thread} {outcome:?}");
                let error = run.error.unwrap();
                assert!(error.contains(reason), "{thread} {error}");
                assert!(run.turn_id.is_none(), "{thread}");
                let pinned: Option<String> =
                    sqlx::query_scalar("SELECT discord_thread_id FROM routines WHERE id = $1")
                        .bind(&id)
                        .fetch_one(&*pool)
                        .await
                        .unwrap();
                assert_eq!(pinned.as_deref(), Some(thread_text.as_str()), "{thread}");
            }

            assert_eq!(runtime.reservations.load(Relaxed), 0);
            for channel in [7270, 7271, 7274, 7275] {
                let channel = ChannelId::new(channel);
                assert!(runtime.claude.peek(channel).is_none());
                assert!(runtime.antigravity.peek(channel).is_none());
            }
            assert_eq!(writes.load(Relaxed), 0, "no replacement thread was created");
            server.abort();
            pool.close().await;
            db.drop().await;
        }

        /// Boot sync records one parent for Claude and Codex in both the legacy columns and
        /// `provider_channels`; a Codex routine's saved thread under it starts on Codex.
        #[tokio::test(flavor = "current_thread")]
        async fn a_parent_shared_by_providers_starts_the_chosen_one_pg() {
            use axum::{Json, Router, http::StatusCode, routing::get};

            let _root = crate::config::TestRuntimeRootGuard::new();
            let (db, pool, store) =
                setup(&[("pc", "claude", None, Some("7280"), Some("7280"))]).await;
            sqlx::query(
                "UPDATE agents SET provider_channels = '{\"claude\":\"7280\",\"codex\":\"7280\"}' WHERE id = 'pc'",
            )
            .execute(&pool)
            .await
            .unwrap();

            let writes = Arc::new(AtomicU64::new(0));
            let posts = writes.clone();
            let app = Router::new()
                .route("/api/v10/channels/{thread}", get(|axum::extract::Path(thread): axum::extract::Path<String>| async move {
                    Json(json!({"id": thread, "type": 11, "guild_id": "1", "parent_id": "7280",
                        "name": "routine", "thread_metadata": {"archived": false, "auto_archive_duration": 1440,
                        "archive_timestamp": "2026-12-08T00:00:00Z", "locked": false}}))
                }))
                .fallback(move || async move {
                    posts.fetch_add(1, Relaxed);
                    StatusCode::BAD_REQUEST
                });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let runtime = Arc::new(MailboxRuntime {
                http: Arc::new(
                    HttpBuilder::new("test-token")
                        .proxy(format!("http://{address}"))
                        .ratelimiter_disabled(true)
                        .build(),
                ),
                claude: ChannelMailboxRegistry::default(),
                codex: ChannelMailboxRegistry::default(),
                antigravity: ChannelMailboxRegistry::default(),
                reservations: AtomicU64::new(0),
                unregistered: Default::default(),
            });
            let pool = Arc::new(pool);
            let executor = RoutineAgentExecutor::new(
                pool.clone(),
                Some(runtime.clone()),
                RoutineAgentPorts {
                    bot_http: Some(runtime.clone()),
                    failure_admission: runtime.clone(),
                    owner_input: None,
                    process: None,
                    session_controller: RoutineSessionController::new(
                        pool.clone(),
                        runtime.clone(),
                    ),
                },
                60,
            )
            .with_headless_fresh_agents(true);

            let id = attach(&store, "pc", "fresh", choice("codex", None)).await;
            store
                .patch_routine(
                    &id,
                    RoutinePatch {
                        discord_thread_id: Some(Some("7281".into())),
                        ..RoutinePatch::default()
                    },
                )
                .await
                .unwrap()
                .unwrap();

            let outcome = start(&executor, &store, &id).await;
            assert_eq!(outcome.status, "running", "{outcome:?}");
            let run = store.list_runs(&id, 1).await.unwrap().pop().unwrap();
            let result = run.result_json.unwrap();
            assert_eq!(result["provider"], "codex");
            assert_eq!(result["parent_channel_id"], "7280");
            let thread = ChannelId::new(7281);
            let admitted = runtime.codex.peek(thread).unwrap().snapshot().await;
            assert!(admitted.active_user_message_id.is_some());
            assert!(runtime.claude.peek(thread).is_none());
            assert_eq!(runtime.reservations.load(Relaxed), 1);
            assert_eq!(writes.load(Relaxed), 0);
            server.abort();
            pool.close().await;
            db.drop().await;
        }

        /// A retired provider's legacy primary channel is no Claude channel: a thread under it
        /// fails the run before any reservation instead of entering the Claude mailbox.
        #[tokio::test(flavor = "current_thread")]
        async fn a_retired_providers_legacy_parent_is_not_claimed_by_claude_pg() {
            use axum::{Json, Router, http::StatusCode, routing::get};

            let _root = crate::config::TestRuntimeRootGuard::new();
            let (db, pool, store) = setup(&[("pg", "gemini", Some("7290"), None, None)]).await;

            let writes = Arc::new(AtomicU64::new(0));
            let posts = writes.clone();
            let app = Router::new()
                .route("/api/v10/channels/{thread}", get(|axum::extract::Path(thread): axum::extract::Path<String>| async move {
                    Json(json!({"id": thread, "type": 11, "guild_id": "1", "parent_id": "7290",
                        "name": "routine", "thread_metadata": {"archived": false, "auto_archive_duration": 1440,
                        "archive_timestamp": "2026-12-08T00:00:00Z", "locked": false}}))
                }))
                .fallback(move || async move {
                    posts.fetch_add(1, Relaxed);
                    StatusCode::BAD_REQUEST
                });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let runtime = Arc::new(MailboxRuntime {
                http: Arc::new(
                    HttpBuilder::new("test-token")
                        .proxy(format!("http://{address}"))
                        .ratelimiter_disabled(true)
                        .build(),
                ),
                claude: ChannelMailboxRegistry::default(),
                codex: ChannelMailboxRegistry::default(),
                antigravity: ChannelMailboxRegistry::default(),
                reservations: AtomicU64::new(0),
                unregistered: Default::default(),
            });
            let pool = Arc::new(pool);
            let executor = RoutineAgentExecutor::new(
                pool.clone(),
                Some(runtime.clone()),
                RoutineAgentPorts {
                    bot_http: Some(runtime.clone()),
                    failure_admission: runtime.clone(),
                    owner_input: None,
                    process: None,
                    session_controller: RoutineSessionController::new(
                        pool.clone(),
                        runtime.clone(),
                    ),
                },
                60,
            )
            .with_headless_fresh_agents(true);

            let id = attach(&store, "pg", "fresh", ProviderChoice::default()).await;
            store
                .patch_routine(
                    &id,
                    RoutinePatch {
                        discord_thread_id: Some(Some("7291".into())),
                        ..RoutinePatch::default()
                    },
                )
                .await
                .unwrap()
                .unwrap();

            let outcome = start(&executor, &store, &id).await;
            let run = store.list_runs(&id, 1).await.unwrap().pop().unwrap();
            assert_eq!(run.status, "failed", "{outcome:?}");
            let error = run.error.unwrap();
            assert!(error.contains("does not own a unique provider"), "{error}");
            assert!(run.turn_id.is_none());
            assert_eq!(runtime.reservations.load(Relaxed), 0);
            for channel in [7290, 7291] {
                let channel = ChannelId::new(channel);
                assert!(runtime.claude.peek(channel).is_none());
                assert!(runtime.codex.peek(channel).is_none());
            }
            assert_eq!(writes.load(Relaxed), 0);
            server.abort();
            pool.close().await;
            db.drop().await;
        }

        /// A retired agent's legacy parent stays ownerless even when a Codex channel remains:
        /// a Codex routine's thread under it fails before its key instead of moving to Codex.
        #[tokio::test(flavor = "current_thread")]
        async fn an_ownerless_parent_is_not_replaced_on_a_remaining_provider_pg() {
            use axum::{Json, Router, http::StatusCode, routing::get};

            let _root = crate::config::TestRuntimeRootGuard::new();
            let (db, pool, store) =
                setup(&[("pg", "gemini", Some("7300"), None, Some("7302"))]).await;
            sqlx::query("UPDATE agents SET discord_channel_alt = '7302' WHERE id = 'pg'")
                .execute(&pool)
                .await
                .unwrap();

            let writes = Arc::new(AtomicU64::new(0));
            let posts = writes.clone();
            let app = Router::new()
                .route("/api/v10/channels/{thread}", get(|axum::extract::Path(thread): axum::extract::Path<String>| async move {
                    Json(json!({"id": thread, "type": 11, "guild_id": "1", "parent_id": "7300",
                        "name": "routine", "thread_metadata": {"archived": false, "auto_archive_duration": 1440,
                        "archive_timestamp": "2026-12-08T00:00:00Z", "locked": false}}))
                }))
                .fallback(move || async move {
                    posts.fetch_add(1, Relaxed);
                    StatusCode::BAD_REQUEST
                });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let runtime = Arc::new(MailboxRuntime {
                http: Arc::new(
                    HttpBuilder::new("test-token")
                        .proxy(format!("http://{address}"))
                        .ratelimiter_disabled(true)
                        .build(),
                ),
                claude: ChannelMailboxRegistry::default(),
                codex: ChannelMailboxRegistry::default(),
                antigravity: ChannelMailboxRegistry::default(),
                reservations: AtomicU64::new(0),
                unregistered: Default::default(),
            });
            let pool = Arc::new(pool);
            let executor = RoutineAgentExecutor::new(
                pool.clone(),
                Some(runtime.clone()),
                RoutineAgentPorts {
                    bot_http: Some(runtime.clone()),
                    failure_admission: runtime.clone(),
                    owner_input: None,
                    process: None,
                    session_controller: RoutineSessionController::new(
                        pool.clone(),
                        runtime.clone(),
                    ),
                },
                60,
            )
            .with_headless_fresh_agents(true);

            let id = attach(&store, "pg", "fresh", choice("codex", None)).await;
            store
                .patch_routine(
                    &id,
                    RoutinePatch {
                        discord_thread_id: Some(Some("7301".into())),
                        ..RoutinePatch::default()
                    },
                )
                .await
                .unwrap()
                .unwrap();

            let outcome = start(&executor, &store, &id).await;
            let run = store.list_runs(&id, 1).await.unwrap().pop().unwrap();
            assert_eq!(run.status, "failed", "{outcome:?}");
            let error = run.error.unwrap();
            assert!(error.contains("does not own a unique provider"), "{error}");
            assert!(run.turn_id.is_none());
            let pinned: Option<String> =
                sqlx::query_scalar("SELECT discord_thread_id FROM routines WHERE id = $1")
                    .bind(&id)
                    .fetch_one(&*pool)
                    .await
                    .unwrap();
            assert_eq!(pinned.as_deref(), Some("7301"));
            assert_eq!(runtime.reservations.load(Relaxed), 0);
            for channel in [7300, 7301, 7302] {
                let channel = ChannelId::new(channel);
                assert!(runtime.claude.peek(channel).is_none());
                assert!(runtime.codex.peek(channel).is_none());
            }
            assert_eq!(writes.load(Relaxed), 0, "no replacement thread was created");
            server.abort();
            pool.close().await;
            db.drop().await;
        }

        /// A Codex agent's runtime never registers, so its run falls back to a Claude agent with
        /// its own channel: the saved thread under the Codex parent moves to the fallback's channel.
        #[tokio::test(flavor = "current_thread")]
        async fn a_fallback_agent_moves_the_saved_thread_to_its_own_channel_pg() {
            use axum::{
                Json, Router,
                http::StatusCode,
                routing::{get, post},
            };

            let _root = crate::config::TestRuntimeRootGuard::new();
            let (db, pool, store) = setup(&[
                ("pa", "codex", None, None, Some("7310")),
                ("pb", "claude", None, Some("7312"), None),
            ])
            .await;

            let thread = |id: &str, parent: &str| {
                json!({"id": id, "type": 11, "guild_id": "1", "parent_id": parent,
                    "name": "routine", "thread_metadata": {"archived": false, "auto_archive_duration": 1440,
                    "archive_timestamp": "2026-12-08T00:00:00Z", "locked": false}})
            };
            let writes = Arc::new(AtomicU64::new(0));
            let posts = writes.clone();
            let creates = Arc::new(AtomicU64::new(0));
            let made = creates.clone();
            let app = Router::new()
                .route(
                    "/api/v10/channels/{thread}",
                    get(
                        move |axum::extract::Path(id): axum::extract::Path<String>| async move {
                            Json(thread(&id, if id == "7313" { "7312" } else { "7310" }))
                        },
                    ),
                )
                .route(
                    "/api/v10/channels/7312/threads",
                    post(move || async move {
                        made.fetch_add(1, Relaxed);
                        Json(thread("7313", "7312"))
                    }),
                )
                .fallback(move || async move {
                    posts.fetch_add(1, Relaxed);
                    StatusCode::BAD_REQUEST
                });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let runtime = Arc::new(MailboxRuntime {
                http: Arc::new(
                    HttpBuilder::new("test-token")
                        .proxy(format!("http://{address}"))
                        .ratelimiter_disabled(true)
                        .build(),
                ),
                claude: ChannelMailboxRegistry::default(),
                codex: ChannelMailboxRegistry::default(),
                antigravity: ChannelMailboxRegistry::default(),
                reservations: AtomicU64::new(0),
                unregistered: Some(ProviderKind::Codex).into(),
            });
            let pool = Arc::new(pool);
            let executor = RoutineAgentExecutor::new(
                pool.clone(),
                Some(runtime.clone()),
                RoutineAgentPorts {
                    bot_http: Some(runtime.clone()),
                    failure_admission: runtime.clone(),
                    owner_input: None,
                    process: None,
                    session_controller: RoutineSessionController::new(
                        pool.clone(),
                        runtime.clone(),
                    ),
                },
                60,
            )
            .with_headless_fresh_agents(true);

            let id = attach(&store, "pa", "fresh", ProviderChoice::default()).await;
            store
                .patch_routine(
                    &id,
                    RoutinePatch {
                        discord_thread_id: Some(Some("7311".into())),
                        fallback_agent_id: Some(Some("pb".into())),
                        ..RoutinePatch::default()
                    },
                )
                .await
                .unwrap()
                .unwrap();

            let deferred = start(&executor, &store, &id).await;
            assert_eq!(deferred.status, "deferred", "{deferred:?}");
            // The Codex runtime stays away past the deferral window.
            let opened = chrono::Utc::now() - chrono::Duration::minutes(11);
            sqlx::query(
                "UPDATE routine_runs
                 SET result_json = jsonb_set(result_json, '{deferred_since}', to_jsonb($2::text)),
                     next_retry_at = NOW() - INTERVAL '1 second'
                 WHERE id = $1",
            )
            .bind(&deferred.run_id)
            .bind(opened.to_rfc3339())
            .execute(&*pool)
            .await
            .unwrap();

            let polled = executor.poll_agent_runs(&store, 10, false).await.unwrap();
            let run = store.list_runs(&id, 1).await.unwrap().pop().unwrap();
            assert_eq!(run.status, "running", "{polled:?} {:?}", run.error);
            let result = run.result_json.unwrap();
            assert_eq!(result["attempt_kind"], "fallback", "{result}");
            assert_eq!(result["agent_id"], "pb");
            assert_eq!(result["provider"], "claude");
            assert_eq!(result["discord_thread_id"], "7313");
            let moved = ChannelId::new(7313);
            let admitted = runtime.claude.peek(moved).unwrap().snapshot().await;
            assert!(admitted.active_user_message_id.is_some());
            for channel in [7310, 7311, 7313] {
                assert!(runtime.codex.peek(ChannelId::new(channel)).is_none());
            }
            assert!(runtime.claude.peek(ChannelId::new(7311)).is_none());
            assert_eq!(runtime.reservations.load(Relaxed), 1);
            let pinned: Option<String> =
                sqlx::query_scalar("SELECT discord_thread_id FROM routines WHERE id = $1")
                    .bind(&id)
                    .fetch_one(&*pool)
                    .await
                    .unwrap();
            assert_eq!(
                pinned.as_deref(),
                Some("7311"),
                "the fallback's thread pins only its run"
            );
            // Codex comes back: the next run starts on the routine's own thread under its parent.
            assert!(
                store
                    .fail_agent_run(&run.id, "fallback ended", None, None)
                    .await
                    .unwrap()
            );
            *runtime.unregistered.lock().unwrap() = None;
            let next = start(&executor, &store, &id).await;
            assert_eq!(next.status, "running", "{next:?}");
            let resumed = runtime
                .codex
                .peek(ChannelId::new(7311))
                .unwrap()
                .snapshot()
                .await;
            assert!(resumed.active_user_message_id.is_some());
            assert_eq!(creates.load(Relaxed), 1);
            assert_eq!(writes.load(Relaxed), 0);
            server.abort();
            pool.close().await;
            db.drop().await;
        }
    }
}

#[cfg(all(test, unix))]
#[path = "."]
mod ke_services_unix_test_host {
    #[path = "services/turn_orchestrator/queued_head/v2/owner_tests.rs"]
    mod queued_head_owner_tests;
}

#[cfg(test)]
#[path = "."]
mod launch {
    #[path = "."]
    mod ke_turn_tests {
        #[path = "services/turn_orchestrator/queued_head/v2/origin_tests.rs"]
        mod queued_head_v2_origin;
    }
}

// Marks this binary's test process before libtest starts threads, as the parent does for its own.
#[cfg(test)]
#[path = "config/runtime_root_guard/test_process.rs"]
mod test_process;

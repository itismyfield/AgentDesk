mod attachments {
    mod attachment_tests {
        use agentdesk::router_test_support::is_allowed_discord_attachment_url;

        #[test]
        fn discord_attachment_url_guard_allows_discord_cdn_hosts() {
            assert!(is_allowed_discord_attachment_url(
                "https://cdn.discordapp.com/attachments/1/2/file.txt"
            ));
            assert!(is_allowed_discord_attachment_url(
                "https://media.discordapp.net/attachments/1/2/image.png"
            ));
        }

        #[test]
        fn discord_attachment_url_guard_rejects_ssrf_shapes() {
            assert!(!is_allowed_discord_attachment_url(
                "http://cdn.discordapp.com/attachments/1/2/file.txt"
            ));
            assert!(!is_allowed_discord_attachment_url(
                "https://cdn.discordapp.com.evil.test/attachments/1/2/file.txt"
            ));
            assert!(!is_allowed_discord_attachment_url(
                "https://127.0.0.1/attachments/1/2/file.txt"
            ));
            assert!(!is_allowed_discord_attachment_url("not a url"));
        }
    }
}

mod session_strategy_lifecycle_tests {
    use adk_discord::services::discord::placeholder_live_events::PlaceholderLiveEvents;
    use adk_discord::services::discord::turn_bridge::process_resumed_event;
    use adk_runtime::services::observability::turn_lifecycle::TurnEvent;
    use adk_runtime::services::provider::ProviderKind;
    #[cfg(unix)]
    use adk_runtime::services::tui_turn_state::TuiTurnState;
    use agentdesk::router_test_support::planned_session_strategy_event;
    #[cfg(unix)]
    use agentdesk::router_test_support::{
        HostedTuiPromptReadinessSnapshot, classify_claude_tui_followup_submission,
    };
    use poise::serenity_prelude as serenity;

    #[test]
    fn herdr_restart_classifies_reconnect_without_restore_banner() {
        let selected = "provider-session-123";
        for provider in [ProviderKind::Claude, ProviderKind::Codex] {
            for activity in ["idle", "busy"] {
                let events = PlaceholderLiveEvents::default();
                let channel = serenity::ChannelId::new(3_654);
                let render = |event: Option<&TurnEvent>| {
                    if let Some(event) = event {
                        events.set_session_panel_lifecycle_event(
                            channel,
                            None,
                            event.meta().kind,
                            &event.details_json_for_test(),
                        );
                    }
                    events.claim_session_banner_line(channel, &provider)
                };
                let selected_event =
                    planned_session_strategy_event(true, Some(selected), "selector_loaded", None);
                assert!(
                    render(selected_event.as_ref()).is_none(),
                    "{provider:?} {activity}: selector on the reconnected execution must not produce a banner"
                );
                assert!(selected_event.is_none());
                let banner = render(Some(&process_resumed_event(selected)))
                    .expect("confirmed successor resume produces the existing banner");
                assert!(banner.contains("기존 세션 복원"));
                assert!(
                    events
                        .claim_session_banner_line(channel, &provider)
                        .is_none()
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn claude_busy_followup_defers_to_queue_without_readiness_poll() {
        for busy in [TuiTurnState::Streaming, TuiTurnState::UserSubmitted] {
            assert!(
                busy.is_busy(),
                "{busy:?} must be the gate that skips the 45s readiness poll"
            );
            let snapshot = HostedTuiPromptReadinessSnapshot::jsonl_authoritative(true);
            let diagnostic = classify_claude_tui_followup_submission(
                &snapshot,
                "attached",
                None,
                "missing",
                busy,
                "AgentDesk-claude-adk-cc",
            )
            .expect("busy turn must yield a defer diagnostic");
            assert!(
                diagnostic.previous_tui_turn_still_running,
                "genuine busy turn must mark previous_tui_turn_still_running"
            );
            assert_eq!(diagnostic.transcript_turn_state, busy);
        }
    }
}

mod headless_turn {
    mod fresh_routine_tests {
        use adk_runtime::services::provider::ProviderKind;
        use agentdesk::router_test_support::{
            fresh_routine_turn_for_test as fresh_routine_turn,
            persist_boundary_before_provider_clear_for_test as persist_boundary_before_provider_clear,
        };
        use serde_json::json;
        use std::cell::RefCell;

        #[test]
        fn explicit_fresh_routine_is_fresh_for_every_channel_path() {
            assert!(fresh_routine_turn(Some(&json!({
                "routine_id": "routine-1",
                "is_dm": true,
                "execution_strategy": "fresh"
            }))));
            assert!(fresh_routine_turn(Some(&json!({
                "routine_id": "routine-1",
                "is_dm": false,
                "execution_strategy": "fresh"
            }))));
            assert!(fresh_routine_turn(Some(&json!({
                "routine_id": "routine-1",
                "execution_strategy": "fresh"
            }))));
        }

        #[test]
        fn two_dm_routines_on_one_agent_do_not_share_a_tmux_session() {
            let provider = ProviderKind::Claude;
            let first = provider
                .build_tmux_session_name("routine family-profile-probe-obujang-morning - obujang");
            let second = provider
                .build_tmux_session_name("routine family-profile-probe-obujang-evening - obujang");

            assert_ne!(
                first, second,
                "routine-name-first labels must survive the 44-char tmux truncation"
            );
        }

        #[tokio::test]
        async fn fresh_routine_path_does_not_clear_provider_when_boundary_fails() {
            let events = RefCell::new(Vec::new());

            let result = persist_boundary_before_provider_clear(
                true,
                true,
                || async {
                    events.borrow_mut().push("boundary");
                    Err::<(), _>("persistence failed")
                },
                || async {
                    events.borrow_mut().push("clear");
                },
            )
            .await;

            assert_eq!(result, Err("persistence failed"));
            assert_eq!(events.into_inner(), vec!["boundary"]);
        }
    }
}

mod intake_turn {
    mod placeholder_handoff {
        mod tests {
            use adk_discord::services::discord::gateway::ClassifiedOutboundEditError;
            use adk_engine::services::discord::busy_followup_retry_store as store;
            use adk_runtime::config::{TestEnvVarGuard, shared_test_env_lock};
            use adk_runtime::services::provider::ProviderKind;
            use agentdesk::router_test_support::apply_bound_notice_edit_result;
            use poise::serenity_prelude::{ChannelId, MessageId};

            #[test]
            fn only_confirmed_missing_replaces_bound_busy_notice_4888() {
                let _lock = shared_test_env_lock()
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                let root = tempfile::tempdir().expect("runtime root");
                let _guard = TestEnvVarGuard::set_path_after_shared_test_env_lock(
                    "AGENTDESK_ROOT_DIR",
                    root.path(),
                );
                let provider = ProviderKind::Claude;
                let channel_id = ChannelId::new(100_000_004_888_401);
                let user_msg_id = MessageId::new(100_000_004_888_402);
                let notice = MessageId::new(100_000_004_888_403);
                store::bind_notice_if_absent(
                    &provider,
                    channel_id.get(),
                    user_msg_id.get(),
                    notice.get(),
                )
                .expect("bind notice");
                store::record_busy_retry(
                    &provider,
                    channel_id.get(),
                    user_msg_id.get(),
                    notice.get(),
                )
                .expect("seed aggregate retry count");

                for reason in [
                    "429 rate limited",
                    "500 server error",
                    "503 unavailable",
                    "network timeout",
                ] {
                    assert_eq!(
                        apply_bound_notice_edit_result(
                            &provider,
                            channel_id,
                            user_msg_id,
                            notice,
                            Err(ClassifiedOutboundEditError::Other(reason.to_string())),
                        ),
                        Err(Some(notice))
                    );
                    let preserved = store::load(&provider, channel_id.get(), user_msg_id.get())
                        .expect("ambiguous failure preserves binding");
                    assert_eq!(preserved.notice_message_id, notice.get());
                    assert_eq!(preserved.busy_retry_count, 1);
                }

                for round in 1..store::MAX_BUSY_RETRY_COUNT {
                    let card = MessageId::new(notice.get() + u64::from(round));
                    let missing =
                        ClassifiedOutboundEditError::ConfirmedMissing("404 (10008)".to_string());
                    let previous = MessageId::new(card.get() - 1);
                    let result = apply_bound_notice_edit_result(
                        &provider,
                        channel_id,
                        user_msg_id,
                        previous,
                        Err(missing),
                    );
                    assert_eq!(result, Err(None));
                    let rebound = store::bind_notice_if_absent(
                        &provider,
                        channel_id.get(),
                        user_msg_id.get(),
                        card.get(),
                    )
                    .expect("replacement binds");
                    assert_eq!(rebound.notice_message_id, card.get(), "round {round}");
                    assert_eq!(rebound.busy_retry_count, round, "round {round}");
                    let charged = store::record_busy_retry(
                        &provider,
                        channel_id.get(),
                        user_msg_id.get(),
                        card.get(),
                    )
                    .expect("retry recorded");
                    assert_eq!(charged.state.busy_retry_count, round + 1, "round {round}");
                    assert_eq!(charged.capped, round + 1 == store::MAX_BUSY_RETRY_COUNT);
                }
                assert!(store::is_capped(
                    &provider,
                    channel_id.get(),
                    user_msg_id.get()
                ));
            }
        }
    }
}

mod pre_admission_control {
    mod pre_admission_control_tests {
        use adk_runtime::services::provider::ProviderKind;
        use agentdesk::router_test_support::{
            GoalCommandKind, GoalLifecycleCommand, PreAdmissionRoute, route_pre_admission,
        };

        const NO_RESET: (bool, bool) = (false, false);

        fn cont() -> PreAdmissionRoute {
            PreAdmissionRoute::Continue(GoalCommandKind::NotGoal)
        }

        fn codex(text: &str) -> PreAdmissionRoute {
            route_pre_admission(&ProviderKind::Codex, Some(true), NO_RESET, false, text)
        }

        #[test]
        fn route_branch_table_is_pinned() {
            let chained = PreAdmissionRoute::Continue(GoalCommandKind::ChainedStart);
            let fresh = PreAdmissionRoute::Continue(GoalCommandKind::FreshStart);
            let clear = PreAdmissionRoute::GoalLifecycle(GoalLifecycleCommand::Clear);
            let model = |args: &str| PreAdmissionRoute::LocalControl {
                name: "/model".to_string(),
                args: args.to_string(),
            };
            let reject = |raw: &str| PreAdmissionRoute::RejectControl {
                raw_name: raw.to_string(),
            };
            let carried = |text: &str| {
                route_pre_admission(&ProviderKind::Codex, Some(true), NO_RESET, true, text)
            };
            assert_eq!(codex("/goal 작업"), chained);
            assert_eq!(codex("/goal --fresh 작업"), fresh);
            assert_eq!(codex("/goal clear"), clear);
            assert_eq!(codex("/model"), model(""));
            assert_eq!(codex("/model gpt-5.6-codex"), model("gpt-5.6-codex"));
            assert_eq!(codex("/tmp 용량을 설명해줘"), cont());
            assert_eq!(codex("/model\n실제 요청"), cont());
            assert_eq!(codex("/frobnicate"), reject("/frobnicate"));
            assert_eq!(carried("/model"), cont());
            assert_eq!(carried("/frobnicate"), cont());
            assert_eq!(carried("/goal clear"), clear);
        }
    }
}

mod provider_isolation {
    mod thread_role_inheritance_tests {
        use adk_discord::services::discord::turn_stop::tmux_runtime_paths;
        use adk_runtime::config::{TestEnvVarGuard, test_env_lock};
        use adk_runtime::services::agent_protocol::RuntimeHandoffKind;
        use agentdesk::router_test_support::{
            prelaunch_inflight_runtime_seed_from_paths, prelaunch_watcher_output_path,
        };

        #[test]
        fn prelaunch_claude_tui_seed_omits_wrapper_output_but_preserves_fifo() {
            let seed = prelaunch_inflight_runtime_seed_from_paths(
                "AgentDesk-claude-seed",
                "/runtime/wrapper-stream.log".to_string(),
                "/runtime/input.fifo".to_string(),
                true,
                Some(RuntimeHandoffKind::ClaudeTui),
                None,
            );
            assert_eq!(seed.0.as_deref(), Some("AgentDesk-claude-seed"));
            assert_eq!(
                seed.1, None,
                "ClaudeTui must wait for RuntimeReady transcript binding"
            );
            assert_eq!(seed.2.as_deref(), Some("/runtime/input.fifo"));
            assert_eq!(seed.3, 0);
        }

        #[test]
        fn codex_tui_prelaunch_without_raw_seed_keeps_the_wrapper_end_offset() {
            let _env_lock = test_env_lock::acquire_shared_test_env_lock();
            let root = tempfile::tempdir().unwrap();
            let _root = TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "AGENTDESK_ROOT_DIR",
                root.path(),
            );
            let session = "AgentDesk-codex-fallback";
            let wrapper_path = tmux_runtime_paths(session).0;
            std::fs::create_dir_all(std::path::Path::new(&wrapper_path).parent().unwrap()).unwrap();
            std::fs::write(&wrapper_path, b"0123456789").unwrap();
            let seed = |session_exists| {
                prelaunch_inflight_runtime_seed_from_paths(
                    session,
                    wrapper_path.clone(),
                    "/runtime/input".into(),
                    session_exists,
                    Some(RuntimeHandoffKind::CodexTui),
                    None,
                )
            };
            let live = seed(true);
            assert_eq!(
                (live.1.as_deref(), live.3),
                (Some(wrapper_path.as_str()), 10),
                "a live session must keep the wrapper end offset, not restart from 0"
            );
            let dead = seed(false);
            assert_eq!((dead.1.as_deref(), dead.3), (None, 0));
            assert_eq!(
                prelaunch_watcher_output_path(
                    dead.0.as_deref(),
                    dead.1.as_deref(),
                    Some(RuntimeHandoffKind::CodexTui),
                ),
                Some(wrapper_path),
                "the dead-row watcher fallback must reconstruct exactly the prelaunch wrapper path",
            );
        }

        use adk_discord::services::discord::session_runtime::{
            DiscordSession, create_git_worktree, reconstruct_managed_worktree_metadata,
        };
        use adk_runtime::config::set_agentdesk_root_for_test;
        use adk_runtime::services::{git::GitCommand, provider::ProviderKind};
        use agentdesk::router_test_support::reconstruct_unowned_managed_worktree;
        use poise::serenity_prelude::ChannelId;

        #[test]
        fn managed_linked_worktree_skips_provider_reisolation_without_session_state() {
            let root = tempfile::tempdir().unwrap();
            let _env = set_agentdesk_root_for_test(root.path());
            let repo = root.path().join("repo");
            std::fs::create_dir(&repo).unwrap();

            let git = |args: &[&str]| {
                GitCommand::new()
                    .repo(&repo)
                    .args(args)
                    .run_output()
                    .unwrap();
            };
            git(&["init", "-b", "main"]);
            git(&["config", "user.email", "provider-isolation@test.invalid"]);
            git(&["config", "user.name", "Provider Isolation Test"]);
            std::fs::write(repo.join("README"), "test").unwrap();
            git(&["add", "README"]);
            git(&["commit", "-m", "initial"]);

            let (worktree_path, _) = create_git_worktree(
                repo.to_str().unwrap(),
                "restart-reisolation",
                "test-provider",
            )
            .unwrap();

            let mut session = DiscordSession {
                session_id: Some("preserved-session".to_string()),
                memento_context_loaded: true,
                memento_reflected: false,
                current_path: Some(worktree_path.clone()),
                history: Vec::new(),
                pending_uploads: Vec::new(),
                cleared: false,
                channel_id: Some(43_170_001),
                channel_name: Some("restart-reisolation".to_string()),
                category_name: None,
                last_active: tokio::time::Instant::now(),
                worktree: None,
                born_generation: 0,
            };
            reconstruct_managed_worktree_metadata(
                &mut session,
                &ProviderKind::Claude,
                ChannelId::new(43_170_001),
                &worktree_path,
            );

            assert!(session.worktree.is_some());
            assert_eq!(session.session_id.as_deref(), Some("preserved-session"));

            let mut conflicted_session = DiscordSession {
                worktree: None,
                ..session.clone()
            };
            assert!(!reconstruct_unowned_managed_worktree(
                &mut conflicted_session,
                Some("owner-channel"),
                &ProviderKind::Claude,
                ChannelId::new(43_170_003),
                &worktree_path,
            ));
            assert!(conflicted_session.worktree.is_none());

            git(&["-C", &worktree_path, "checkout", "--detach"]);
            let mut detached_session = DiscordSession {
                worktree: None,
                ..session.clone()
            };
            reconstruct_managed_worktree_metadata(
                &mut detached_session,
                &ProviderKind::Claude,
                ChannelId::new(43_170_002),
                &worktree_path,
            );
            assert!(detached_session.worktree.is_none());
        }
    }
}

#[path = "../../../../../src/services/discord/router/message_handler/provider_dispatch"]
mod provider_dispatch {
    #[cfg(unix)]
    mod owner_input {
        #[path = "../../intake_turn/owned_busy"]
        mod owned_busy {
            #[path = "."]
            mod dead_bound {
                #[path = "dead_bound_tests.rs"]
                mod tests;
            }
        }
    }
}

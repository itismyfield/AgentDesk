use super::*;
    use crate::services::provider::cancel_token_claude_interrupt::HOSTED_SETTLEMENT_OVERRIDE;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_codex_tail_error_never_announces_readiness_or_replaces_the_core_execution_pg() {
        use crate::services::session_host::{
            HostKind, hosted_turn_launch::tests::Rig, registry::CoreExecution,
        };
        use crate::services::tui_prompt_dedupe::binding_context::context_path;

        let hc = HostKind::HerdrCore;
        let rig = Rig::start(hc, ProviderKind::Codex, 7_583_812).await;
        rig.answers();
        rig.turn().unwrap();
        let record = rig.record();
        let core = rig.core(hc);
        let target = CoreExecution::of(&record).unwrap();
        let at = record.location.clone().unwrap();
        let context = context_path("codex", &record.execution_nonce).unwrap();
        let before = std::fs::read(&context).unwrap();
        let cancel = Arc::new(CancelToken::new());
        cancel.prepare_hosted_interrupt(ProviderKind::Codex, &record.owner);
        let row = HostedRecord::Known(Box::new(record.clone()));
        let turn = CodexHostedTurn {
            pool: &rig.pool,
            owner: record.owner.clone(),
            channel_id: rig.channel,
            endpoint: HostedLaunchEndpoint {
                execution_node: at.execution_node,
                config_key: at.endpoint_config_key,
                socket_addr: at.socket_addr,
                session_name: at.named_session,
            },
            row: Some(&row),
            session_id: None,
            prompt: "",
            working_dir: &record.owner.runtime_root,
            system_prompt: None,
            allowed_tools: &[],
            model: None,
            effort: None,
            fast_mode: None,
            compact_token_limit: None,
            cancel: Some(cancel.clone()),
            bootstrap: false,
        };
        let id = core.world().sessions[0].conversation.clone();
        for live in [true, false] {
            if !live {
                core.world().sessions[0].end(None);
            }
            let calls = core.world().calls.clone();
            let (send, received) = std::sync::mpsc::channel();
            let old = HOSTED_SETTLEMENT_OVERRIDE.replace(true);
            let result = read_reply(
                &turn,
                &target,
                context.parent().unwrap(),
                0,
                id.clone(),
                send,
            );
            HOSTED_SETTLEMENT_OVERRIDE.set(old);
            assert!(result.unwrap_err().starts_with("read Codex rollout"));
            assert!(
                !received
                    .try_iter()
                    .any(|message| matches!(message, StreamMessage::RuntimeReady { .. }))
            );
            assert!(!cancel_requested(Some(&cancel)));
            assert_eq!(core.world().calls, calls);
            assert_eq!(std::fs::read(&context).unwrap(), before);
            assert_eq!(rig.record(), record);
        }
    }

    #[test]
    fn a_followup_builds_its_turn_start_only_under_settlement() {
        let owner = HostedOwner {
            provider: "codex".into(),
            discord_token_hash: "hash".into(),
            channel_id: "1".into(),
            logical_key: "AgentDesk-codex-observed".into(),
            owner_node: "node".into(),
            runtime_root: "/tmp".into(),
        };
        let mut seen = Vec::new();
        for settled in [false, true] {
            HOSTED_SETTLEMENT_OVERRIDE.set(settled);
            let token = CancelToken::new();
            token.prepare_hosted_interrupt(ProviderKind::Codex, &owner);
            let calls = std::cell::RefCell::new(Vec::new());
            let start = || {
                calls.borrow_mut().push("start");
                None
            };
            let write = || {
                calls.borrow_mut().push("write");
                PlanRun {
                    run: InputRun::Applied,
                    composer_mutated: true,
                    enter_attempted: true,
                }
            };
            assert!(observed_input(Some(&token), "nonce", start, write).is_ok());
            seen.push(calls.into_inner());
        }
        HOSTED_SETTLEMENT_OVERRIDE.set(true);
        assert_eq!(seen, [vec!["write"], vec!["start", "write"]]);
    }
}

#[cfg(test)]
#[cfg(unix)]
mod coldstop_input_tests {
    use super::*;
    use crate::services::provider::hosted_before_start::InputPhase;

    #[test]
    fn coldstop_actual_typed_outcomes_keep_indeterminate_unsubmitted_held() {
        let owner = HostedOwner {
            provider: "codex".into(),
            discord_token_hash: "hash".into(),
            channel_id: "909".into(),
            logical_key: "AgentDesk-codex-coldtyped".into(),
            owner_node: "node".into(),
            runtime_root: "root".into(),
        };
        for (run, untouched) in [
            (
                InputRun::Refused(crate::services::codex_tui::host_input::InputRefusal::Unknown),
                true,
            ),
            (InputRun::Cancelled { confirmed: 0 }, true),
            (
                InputRun::Indeterminate {
                    confirmed: 0,
                    cause: crate::services::claude_tui::host_input::StopCause::Send(
                        "unclear paste".into(),
                    ),
                },
                false,
            ),
        ] {
            let token = CancelToken::new();
            let state = token.prepare_hosted_interrupt(ProviderKind::Codex, &owner);
            let _ = observed_input(
                Some(&token),
                "nonce",
                || None,
                || PlanRun {
                    run,
                    composer_mutated: false,
                    enter_attempted: false,
                },
            )
            .unwrap();
            assert_eq!(
                state.submission.lock().unwrap().phase(),
                if untouched {
                    InputPhase::FinishedUntouched
                } else {
                    InputPhase::MayHaveWritten
                }
            );
        }
    }

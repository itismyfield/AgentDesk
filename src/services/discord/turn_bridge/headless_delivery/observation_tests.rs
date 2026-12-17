use super::*;

#[tokio::test(flavor = "current_thread")]
async fn tui_long_terminal_body_skips_legacy_bridge_post_while_non_tui_delivers() {
    use crate::services::agent_protocol::RuntimeHandoffKind::{
        ClaudeTui, CodexTui, LegacyTmuxWrapper,
    };
    use crate::services::discord::inflight::{clear_inflight_state, save_inflight_state};
    use crate::services::discord::outbound::raw_output::test_support as obs;
    use crate::services::discord::tui_prompt_relay::bridge_gateway::terminal_notice_test_gateway;
    use crate::services::discord::turn_bridge::terminal_outcome_delivery::{
        delivery_epilogue_test_support::{ReplaceBehaviour, TerminalDeliveryDriver},
        run_terminal_outcome_delivery,
    };
    use crate::services::provider::ProviderKind::{Antigravity, Claude, Codex};
    use crate::services::tui_o::channel_policy::{
        Adoption::{Deferred, Pending, Released},
        BootChannels,
    };
    use crate::services::tui_o::cutover::test_override::{force_boot, force_channels};
    let body = "x".repeat(crate::domain::message_split::DISCORD_MSG_LIMIT + 10);
    let cases = [
        (Claude, Some(ClaudeTui), Some(128), None, true, None),
        (
            Codex,
            Some(CodexTui),
            Some(128),
            None,
            true,
            Some("disp-d08"),
        ),
        (Claude, Some(ClaudeTui), None, None, true, None),
        (Codex, Some(CodexTui), None, None, true, None),
        (
            Claude,
            Some(ClaudeTui),
            Some(128),
            Some(Deferred),
            true,
            None,
        ),
        (Claude, Some(ClaudeTui), None, Some(Pending), true, None),
        (
            Claude,
            Some(ClaudeTui),
            Some(128),
            Some(Released),
            true,
            None,
        ),
        (
            Claude,
            Some(LegacyTmuxWrapper),
            Some(128),
            None,
            false,
            None,
        ),
        (Antigravity, None, None, None, false, None),
    ];
    let snap =
        r#"{"dispatch":{"id":"disp-d08","dispatch_type":"implementation","status":"dispatched"}}"#;
    for (provider, kind, end, state_opt, blocked, disp) in cases {
        let replies = if blocked {
            Vec::new()
        } else {
            vec![
                obs::message(9901),
                obs::message(9902),
                obs::reply("204 No Content", &[], ""),
            ]
        };
        let mock = obs::Mock::start(replies).await;
        let api_mock = if disp.is_some() {
            let r = vec![
                obs::reply("200 OK", &[], snap),
                obs::reply("200 OK", &[], r#"{"ok":true}"#),
            ];
            Some(obs::Mock::start(r).await)
        } else {
            None
        };
        let mut driver =
            TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 0).with_body(body.clone());
        let ch = driver.inflight.channel_id;
        let (cand, _boot) = match state_opt {
            Some(st) => {
                let cfg: crate::config::Config = serde_json::from_value(serde_json::json!({
                    "server": {}, "agents": [{"id": "d08", "name": "d08", "channels": {"claude": {"id": ch.to_string(), "runtime": "tui"}}}],
                    "tui_o": {"writer": {"channels": [ch], "late_adopt": st == Deferred}}
                })).unwrap();
                let seed = if st == Deferred { Pending } else { st };
                let boot = BootChannels::validate(&cfg)
                    .unwrap()
                    .seeded_for_test(&cfg, |_, _| Ok([(ch, seed)].into()))
                    .unwrap();
                let cand = boot.candidate(ch).cloned();
                assert_eq!(cand.as_ref().unwrap().peek(), st);
                (cand, force_boot(boot))
            }
            None => (None, force_channels(&[])),
        };
        driver.inflight.provider = provider.as_str().to_string();
        driver.inflight.runtime_kind = kind;
        driver.inflight.turn_start_offset = end.map(|_| 10);
        clear_inflight_state(&Claude, ch);
        clear_inflight_state(&provider, ch);
        save_inflight_state(&driver.inflight).unwrap();
        driver.gateway =
            terminal_notice_test_gateway(Arc::new(obs::client(&mock)), Arc::clone(&driver.shared));
        let (ctx, state) = driver.parts_for_long_delivery(provider.clone(), end, disp);
        let out = if let Some(ref api) = api_mock {
            let port: u16 = api.base.rsplit(':').next().unwrap().parse().unwrap();
            crate::services::discord::internal_api::with_scoped_for_tests(
                port,
                None,
                run_terminal_outcome_delivery(ctx, state),
            )
            .await
        } else {
            run_terminal_outcome_delivery(ctx, state).await
        };
        let reqs = mock.requests();
        if blocked {
            assert!(reqs.is_empty(), "{provider:?}: {reqs:?}");
            assert_eq!(driver.shared.committed_relay_offset(ChannelId::new(ch)), 0);
            assert!(!out.terminal_delivery_committed && out.preserves_inflight());
            assert_eq!(out.inflight_state.response_sent_offset, 0);
            assert!(!out.status_panel_terminal_committed());
            assert!(!out.bridge_should_emit_completion());
            if let Some(api) = api_mock {
                assert!(api.requests().is_empty(), "work dispatch was settled");
            }
            if state_opt == Some(Pending) {
                assert_eq!(cand.unwrap().peek(), Pending);
            }
        } else {
            assert_eq!(reqs.len(), 3, "{provider:?}/{kind:?}/{end:?}");
            assert!(out.terminal_delivery_committed && !out.preserves_inflight());
            if let Some(end) = end {
                assert_eq!(
                    driver.shared.committed_relay_offset(ChannelId::new(ch)),
                    end
                );
            }
        }
        clear_inflight_state(&provider, ch);
    }
}

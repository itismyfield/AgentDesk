use super::super::super::owner_input::herdr_tests::{HerdrOwner, live_source};
use super::*;
use crate::db::dispatched_sessions::hosted_execution::{HostedObservation, HostedState};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::tui_prompt_dedupe::{TuiRuntimeBinding, register_tmux_runtime_binding};
use crate::services::turn_host::{HerdrTurnPlan, TurnHost};
use serde_json::Value;

#[derive(Clone, Default)]
pub(super) struct Trace(pub(super) Arc<std::sync::Mutex<Vec<u8>>>);
impl std::io::Write for Trace {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
async fn state(mailbox: &ChannelMailboxHandle) -> Value {
    mailbox
        .v2_request(|slot| slot.as_ref().ok_or("owner")?.json())
        .await
        .unwrap()
}
async fn grant(mailbox: &ChannelMailboxHandle) -> Front {
    mailbox
        .v2_request(|slot| {
            let owner = slot.as_mut().ok_or("owner")?;
            let front = owner.front().ok_or("front")?;
            owner.grant_front(&front)?;
            Ok(front)
        })
        .await
        .unwrap()
}

/// A rollout whose model turn `turn` still runs.
fn rollout(dir: &std::path::Path, native: &str, turn: &str) -> std::path::PathBuf {
    let path = dir.join(format!("rollout-2026-11-26T09-13-34-{native}.jsonl"));
    let event = |payload: Value| format!("{}\n", json!({"type":"event_msg","payload":payload}));
    let context = json!({"type":"turn_context","payload":{"turn_id":turn,
        "sandbox_policy":{"type":"danger-full-access"}}});
    let body = event(json!({"type":"task_started","turn_id":turn,"root_turn_id":turn}))
        + &format!("{context}\n")
        + &event(json!({"type":"item_completed","turn_id":turn,"item":{"type":"UserMessage"}}));
    std::fs::write(&path, body).unwrap();
    path
}

fn bind(logical: &str, kind: RuntimeHandoffKind, path: &std::path::Path, native: Option<&str>) {
    let binding = TuiRuntimeBinding {
        runtime_kind: kind,
        output_path: path.display().to_string(),
        relay_output_path: None,
        input_fifo_path: None,
        session_id: native.map(str::to_owned),
        last_offset: 0,
        relay_last_offset: None,
    };
    register_tmux_runtime_binding(logical, binding);
}

/// The row a turn on `logical` holds as intake seeded it; on Herdr it names no path.
fn row(logical: &str, output: Option<String>) -> InflightTurnState {
    let text = "turn a".to_string();
    let native = Some("row-native".to_string());
    let (name, tmux) = (Some("adk-cdx".to_string()), Some(logical.to_string()));
    InflightTurnState::new(
        ProviderKind::Codex,
        8_426,
        name,
        7,
        1,
        0,
        text,
        native,
        tmux,
        output,
        None,
        0,
    )
}

fn host(owner: &HerdrOwner, provider: &str, state: HostedState) -> TurnHost {
    let row = Some(HostedObservation::known_fixture(
        owner.record(provider, state),
    ));
    TurnHost::Herdr(Box::new(HerdrTurnPlan {
        endpoint: owner.endpoint(),
        row,
        bootstrap: false,
    }))
}

fn source(
    provider: ProviderKind,
    host: &TurnHost,
    row: &InflightTurnState,
) -> Option<(String, Option<String>)> {
    let session = row.tmux_session_name.clone().unwrap_or_default();
    live_source(provider, host, &session, row)
}

mod clock_tests {
    //! A Decision start waiting before any reserve behind a durable external row keeps its delay
    //! clock unless a live turn holds the channel; with the staged policy off the wait times nothing.
    use super::super::super::super::owner_drive_for_test as owner_drive;
    use super::{CancelToken, ChannelId, PendingQueueItem, ProviderKind};
    use crate::services::claude_tui::owner_input::force_pre_key_hold_for_test;
    use crate::services::discord::inflight::{InflightTurnState, TurnSource, save_inflight_state};
    use crate::services::discord::queue_io::input_owner::admission::{
        Admission, AdmissionTicket, admit_with_context,
    };
    use crate::services::discord::queue_io::input_owner::drive::Handoff;
    use crate::services::turn_orchestrator::ChannelMailboxRegistry;
    use serde_json::json;

    const START_WAITS: &str = "NotSent(\"synthetic_waits_idle\")";

    /// Seeds the channel's durable row: a prior process's Herdr row AgentDesk started ("prior") or
    /// did not ("prior-external"), an unreadable file ("unread"), or a live turn's own ("live").
    fn seed(channel: u64, row: &str) {
        if row == "unread" {
            let root = crate::services::discord::runtime_store::discord_inflight_root().unwrap();
            std::fs::create_dir_all(root.join("claude")).unwrap();
            std::fs::write(root.join("claude").join(format!("{channel}.json")), "{").unwrap();
            return;
        }
        let (k, c, t) = (ProviderKind::Claude, channel, "native".to_string());
        let mut state =
            InflightTurnState::new(k, c, None, 7, c, c + 1, t, None, None, None, None, 0);
        if row != "prior" {
            state.turn_source = TurnSource::ExternalInput;
        }
        if row != "live" {
            state.born_generation = 0;
            state.hosted_execution_nonce = Some("prior".into());
        }
        save_inflight_state(&state).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_decision_start_keeps_its_delay_clock_behind_a_prior_process_herdr_row() {
        const EARLIER: &str = "busy_readiness_unproven";
        let _root = crate::config::TestRuntimeRootGuard::new();
        let registry = ChannelMailboxRegistry::default();
        let dir = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
        let context = json!({"origin":"headless","source":"decision","metadata":{"human_input":
            {"origin_id":"decision:00000000-0000-4000-8000-000000008459"}}});
        for (channel, row, on, kept) in [
            (8_459_271_u64, "prior", true, Some(EARLIER)),
            (8_459_272, "unread", true, Some("start_unproven")),
            (8_459_273, "prior-external", true, Some(EARLIER)),
            (8_459_274, "live", true, None),
            (8_459_275, "live", false, Some(EARLIER)),
            (8_459_276, "active", true, None),
        ] {
            let _switch = on.then(|| force_pre_key_hold_for_test(channel));
            let mailbox = registry.handle(ChannelId::new(channel));
            let path = dir.join(format!("claude/start-clock/{channel}.json"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            mailbox.v2_adopt(path, "input-owner".into()).await.unwrap();
            let original: PendingQueueItem = serde_json::from_value(json!({"author_id":7,
                "message_id":channel,"channel_id":channel,"source_message_ids":[channel],
                "queued_generation":1,"text":"decided"}))
            .unwrap();
            let ticket = AdmissionTicket::new();
            let admitted = admit_with_context(&mailbox, &original, ticket, context.clone()).await;
            assert!(matches!(admitted, Admission::Accepted(_)), "{row}");
            if row == "active" {
                use poise::serenity_prelude::{MessageId, UserId};
                let (token, by) = (std::sync::Arc::new(CancelToken::new()), UserId::new(7));
                let live = mailbox.restore_active_turn(token, by, MessageId::new(9));
                live.await;
            } else {
                seed(channel, row);
            }
            // Every row but the unread one was already timed by an earlier unproven wait.
            if kept != Some("start_unproven") {
                let earlier = mailbox.v2_request(|slot| {
                    let owner = slot.as_mut().ok_or("no owner")?;
                    let front = owner.front().ok_or("no front")?;
                    owner.hold_readiness(&front, EARLIER, 1_000).map(drop)
                });
                earlier.await.unwrap();
            }
            let idle: Handoff = std::sync::Arc::new(|_| Box::pin(async { Err("idle".into()) }));
            let at = (ProviderKind::Claude, channel);
            let drive = owner_drive((mailbox.clone(), None), at, idle, None);
            let mut clocks = Vec::new();
            for pass in 0..2 {
                let front = mailbox.v2_request(|slot| {
                    let owner = slot.as_mut().ok_or("no owner")?;
                    let front = owner.front().ok_or("no front")?;
                    owner.grant_front(&front)?;
                    Ok(front)
                });
                let result = (drive.handoff)(front.await.unwrap()).await;
                assert_eq!(result, Err(START_WAITS.to_string()), "{row} pass {pass}");
                let state = mailbox.v2_request(|slot| slot.as_ref().unwrap().json());
                let state = state.await.unwrap();
                let holds = state["readiness_holds"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let causes: Vec<_> = holds.iter().map(|hold| hold["cause"].as_str()).collect();
                let expected: Vec<_> = kept.iter().map(|cause| Some(*cause)).collect();
                assert_eq!(causes, expected, "{row} on={on} pass {pass}: {state}");
                clocks.push(holds.first().map(|hold| hold["started_at_ms"].clone()));
            }
            assert_eq!(clocks[0], clocks[1], "{row}: one clock across passes");
            let earlier = kept != Some(EARLIER) || clocks[0] == Some(json!(1_000));
            assert!(earlier, "{row}: the earlier clock");
        }
    }
}

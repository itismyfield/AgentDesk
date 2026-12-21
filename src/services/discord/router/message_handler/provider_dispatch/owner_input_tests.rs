use super::super::StreamingTurn;
use super::*;
use crate::services::claude_tui::busy_inject::Timing;
use crate::services::discord::queue_io::input_owner::admission::{AdmissionTicket, admit};
use crate::services::discord::queue_io::input_owner::drive::{Drive, Handoff, claim_turn};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::turn_orchestrator::{ChannelMailboxRegistry, PendingQueueItem};
use serde_json::{Value, json};
use std::fs;
use std::sync::Arc;
use std::time::Duration;

const PROMPT: &str = "owner busy question";
const AUTHOR: &str = "7";
const NAME: &str = "tester";
static OWNER_TIMING: Timing = Timing {
    lock_retries: &[Duration::ZERO, Duration::from_millis(20)],
    settle: Duration::from_millis(30),
    confirm_window: Duration::from_millis(500),
    confirm_poll: Duration::from_millis(10),
};

fn synthetic_id(channel: u64) -> u64 {
    channel + 6_000_000_000_000_000_000
}

#[test]
fn herdr_cold_start_preserves_no_key_proof_through_owned_launch_and_settlement() {
    use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
    use crate::services::claude_tui::{guarded_outcome::SubmissionError, input::PreparationHold};
    use crate::services::discord::queue_io::input_owner::ingress::Hold;
    use crate::services::herdr_launch::HerdrLaunchEndpoint;
    use crate::services::provider::{
        cancel_token_claude_interrupt::HerdrSubmission, herdr_before_start,
    };
    use crate::services::turn_host::HerdrTurnPlan;
    use crate::services::turn_orchestrator::pending_queue_file_path;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .build()
        .unwrap();
    let entered = runtime.enter();
    let provider = ProviderKind::Claude;
    let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
    let host = TurnHost::Herdr(Box::new(HerdrTurnPlan {
        endpoint: HerdrLaunchEndpoint {
            execution_node: "fixture".into(),
            config_key: "fixture".into(),
            socket_addr: "fixture.sock".into(),
            herdr_session: "fixture".into(),
        },
        row: None,
        bootstrap: false,
    }));

    for (channel, modal) in [(7_272_651, false), (7_272_652, true)] {
        let name = format!("owned-cold-{channel}");
        let id = ChannelId::new(channel);
        let mailbox = shared.mailbox(id);
        let message_id = synthetic_id(channel);
        let original = serde_json::from_value(json!({
            "author_id": 7, "channel_id": channel, "message_id": message_id, "text": PROMPT,
            "queued_generation": 1, "source_message_ids": [message_id]
        }))
        .unwrap();
        let (front, claim) = runtime.block_on(async {
            let path = pending_queue_file_path(&provider, &shared.token_hash, id).unwrap();
            mailbox
                .v2_adopt(path, shared.token_hash.clone())
                .await
                .unwrap();
            mailbox
                .v2_admit_ticket(original, name.clone())
                .await
                .unwrap();
            let front = mailbox
                .v2_request(|slot| {
                    let owner = slot.as_mut().unwrap();
                    let front = owner.front().unwrap();
                    assert!(owner.grant_front(&front)?);
                    Ok(front)
                })
                .await
                .unwrap();
            let claim = claim_turn(&mailbox, message_id, &front)
                .await
                .unwrap()
                .unwrap();
            (front, claim)
        });
        let owner = Registration::observed(
            mailbox.clone(),
            ("claude", InputOrigin::Discord, false),
            (&host, &name, None),
            &front.1,
            None,
        )
        .unwrap();
        let turn = fixture_turn(None, &provider, &host, channel, Some(&name), PROMPT);
        let state = turn.cancel.prepare_herdr_interrupt(
            provider.clone(),
            &HostedOwner {
                provider: "claude".into(),
                discord_token_hash: shared.token_hash.clone(),
                channel_id: channel.to_string(),
                logical_key: name.clone(),
                owner_node: "fixture".into(),
                runtime_root: "/fixture".into(),
            },
        );
        let (settled, mut answer) = tokio::sync::oneshot::channel();
        let result = execute_front(
            turn,
            std::sync::mpsc::channel().0,
            claim,
            owner,
            settled,
            |turn, _| {
                let hook = scope::launch_hook().expect("the cold route handed its launch over");
                if !modal {
                    return Err("opaque launch error before reserve".into());
                }
                let target = json!({"host": "herdr", "owner": name, "root": "/fixture",
                                "execution_nonce": format!("{channel:032x}")});
                let source = json!({"kind": "pre_source", "expected_session_id": null,
                                "expected_transcript": null, "binding_watermark": null});
                let logical = name.clone();
                let submit = Box::new(move |frame: String| {
                    assert_eq!(frame, PROMPT);
                    let mut input = state.submission.lock().unwrap();
                    assert!(state.prepare_input(&mut input));
                    state.finish_input(&mut input, HerdrSubmission::Unsubmitted, true);
                    scope::vetoed("fixture has an open dialog, with no key sent");
                    let mut hold = PreparationHold::before_for_test(
                        &logical,
                        "herdr_composer_not_ready",
                        "dialog shown".into(),
                    );
                    hold.modal = true;
                    Err(SubmissionError::Held(hold))
                });
                let result = hook(
                    scope::Lineage::Created,
                    target,
                    source,
                    Some("fixture.sock#pane".into()),
                    submit,
                );
                assert!(herdr_before_start::ended_untouched(&turn.cancel));
                assert_eq!(
                    answer.try_recv(),
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                );
                result
            },
        );
        assert_eq!(answer.try_recv().unwrap(), result);
        let error = result.as_ref().unwrap_err();
        assert!(error.proof().surely_unsent());
        if modal {
            assert_eq!(Hold::from_refusal(error.proof()), Some(Hold::Dialog));
            runtime.block_on(held_effects::settle(
                (&shared, &provider),
                &mailbox,
                channel,
                &front,
                &result,
            ));
            assert_eq!(held_effects::spy::seen(channel), (1, 1));
        } else {
            assert_eq!(error.as_str(), "NotSent(\"owner_start_failed\")");
        }
    }
    drop(entered);
}

#[path = "owner_input_idle_tests.rs"]
pub(super) mod idle;

#[path = "owner_input_settled_front_tests.rs"]
mod settled_front;

fn fixture_turn<'a>(
    pool: Option<&'a sqlx::PgPool>,
    provider: &'a ProviderKind,
    host: &'a TurnHost,
    channel: u64,
    pane: Option<&'a str>,
    prompt: &'a str,
) -> StreamingTurn<'a> {
    StreamingTurn {
        #[cfg(unix)]
        native_context: None,
        pool,
        registration_origin: None,
        agy_foreground: None,
        shared: None,
        provider,
        prompt,
        session_id: None,
        working_dir: "/tmp",
        system_prompt: None,
        allowed_tools: &[],
        cancel: Arc::new(CancelToken::new()),

        tmux_session_name: pane,
        session_key: None,
        host,
        channel_id: channel,
        model: None,
        native_fast_mode: None,
        effort: None,
        codex_goals: None,
        compact_percent: None,
        compact_lower_bound_tokens: 0,
        compact_token_limit: None,
        dispatch_type: None,
        force_fresh: false,
    }
}

#[path = "owner_input_stop_gate_tests.rs"]
mod stop_gate;

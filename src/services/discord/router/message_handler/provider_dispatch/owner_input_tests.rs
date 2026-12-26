use super::super::StreamingTurn;
use super::*;
use crate::services::discord::queue_io::input_owner::admission::{AdmissionTicket, admit};
use crate::services::discord::queue_io::input_owner::drive::{Drive, Handoff, claim_turn};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::{ChannelMailboxRegistry, PendingQueueItem};
use serde_json::{Value, json};
use std::fs;
use std::sync::Arc;
use std::time::Duration;

const PROMPT: &str = "owner busy question";
const AUTHOR: &str = "7";
const NAME: &str = "tester";

fn synthetic_id(channel: u64) -> u64 {
    channel + 6_000_000_000_000_000_000
}

#[test]
fn hosted_cold_start_preserves_no_key_proof_through_owned_launch_and_settlement() {
    use crate::db::dispatched_sessions::hosted_execution::HostedOwner;
    use crate::services::claude_tui::{guarded_outcome::SubmissionError, input::PreparationHold};
    use crate::services::discord::queue_io::input_owner::ingress::Hold;
    use crate::services::hosted_launch::HostedLaunchEndpoint;
    use crate::services::provider::{
        cancel_token_claude_interrupt::HostedSubmission, hosted_before_start,
    };
    use crate::services::turn_host::HostedTurnPlan;
    use crate::services::turn_orchestrator::pending_queue_file_path;

    let root = crate::config::TestRuntimeRootGuard::new();
    let _binding_root =
        crate::services::discord::turn_finalizer::native_prepare::BindingRoot::enter(Some(
            root.path(),
        ));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .build()
        .unwrap();
    let entered = runtime.enter();
    let provider = ProviderKind::Claude;
    let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
    let host = TurnHost::Hosted(Box::new(HostedTurnPlan {
        host: crate::services::session_host::HostKind::HerdrCore,
        endpoint: HostedLaunchEndpoint {
            execution_node: "fixture".into(),
            config_key: "fixture".into(),
            socket_addr: "fixture.sock".into(),
            session_name: "fixture".into(),
        },
        row: None,
        bootstrap: false,
    }));

    for (channel, reserved) in [(7_272_651, false), (7_272_652, true)] {
        let (attempt, _, _) = native_input::tests::cold_attempt(root.path(), channel);
        let name = attempt["target"]["owner"].as_str().unwrap().to_owned();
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
                .v2_adopt(path, format!("claude/{}", shared.token_hash))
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
        let mut owner = Registration::observed(
            mailbox.clone(),
            ("claude", InputOrigin::Discord, false),
            (&host, &name, None),
            &front.1,
            None,
        )
        .unwrap();
        owner.native = Some(native_input::tests::owned_for_test(&shared, &claim));
        let turn =
            StreamingTurn::test_fixture(None, &provider, &host, channel, Some(&name), PROMPT);
        let state = turn.cancel.prepare_hosted_interrupt(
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
                if !reserved {
                    return Err("opaque launch error before reserve".into());
                }
                let (target, source) = (attempt["target"].clone(), attempt["source"].clone());
                let logical = name.clone();
                let submit = Box::new(move |frame: String| {
                    assert_eq!(frame, PROMPT);
                    let mut input = state.submission.lock().unwrap();
                    assert!(state.prepare_input(&mut input));
                    state.finish_input(&mut input, HostedSubmission::Unsubmitted, true);
                    scope::vetoed("no start signal, with no key sent");
                    let hold = PreparationHold::before_for_test(
                        &logical,
                        "hosted_composer_not_ready",
                        "no start signal".into(),
                    );
                    Err(SubmissionError::Held(hold))
                });
                let result = hook(
                    scope::Lineage::Created,
                    target,
                    source,
                    Some("fixture.sock#pane".into()),
                    submit,
                );
                assert!(hosted_before_start::ended_untouched(&turn.cancel));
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
        if reserved {
            assert_eq!(Hold::from_refusal(error.proof()), Some(Hold::ScreenMissing));
            runtime.block_on(held_effects::settle(
                (&shared, &provider),
                &mailbox,
                channel,
                &front,
                &result,
            ));
            assert_eq!(held_effects::spy::seen(channel), (0, 1));
        } else {
            assert_eq!(error.as_str(), "NotSent(\"owner_start_failed\")");
        }
    }
    drop(entered);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_start_held_behind_a_waiting_writer_is_kept_unsent_at_the_cap() {
    use crate::services::discord::queue_io::input_owner::drive::{test_clock, wake};
    const START: u64 = 1_800_000_000_000;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 7_272_842;
    let _on = scope::force_pre_key_hold_for_test(channel);
    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(ChannelId::new(channel));
    let path = crate::services::discord::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join(format!("claude/held-start/{channel}.json"));
    mailbox.v2_adopt(path, "held-start".into()).await.unwrap();
    let message = synthetic_id(channel);
    let original = serde_json::from_value(json!({
        "author_id": 7, "channel_id": channel, "message_id": message, "text": PROMPT,
        "queued_generation": 1, "source_message_ids": [message]
    }))
    .unwrap();
    admit(&mailbox, &original, AdmissionTicket::new()).await;
    test_clock::pin(channel, START);
    let actor = mailbox.clone();
    let handoff: Handoff = Arc::new(move |front| {
        let actor = actor.clone();
        Box::pin(async move {
            hold_start(&actor, ChannelId::new(channel), &front).await;
            held_watch::arm(channel, Box::new(|| Screen::Blocked));
            Err(Failure::veto(NoKey::new(
                Cause::WriterBoot,
                "writer_boot_held",
            )))
        })
    });
    wake(Arc::new(Drive {
        shutdown: None,
        mailbox: mailbox.clone(),
        channel,
        handoff,
        settled: None,
        notice: None,
    }));
    let kept = || mailbox.v2_request(|slot| slot.as_ref().unwrap().json());
    tokio::time::sleep(Duration::from_secs(599)).await;
    let waiting = kept().await.unwrap();
    assert_eq!(waiting["items"][0]["text"], PROMPT, "{waiting}");
    tokio::time::sleep(Duration::from_secs(3)).await;
    let capped = kept().await.unwrap();
    assert_eq!(capped["items"], json!([]), "{capped}");
    let retained = &capped["retained_inputs"][0];
    assert_eq!(retained["disposition"], "known_not_sent", "{capped}");
}

#[path = "owner_input_idle_tests.rs"]
pub(super) mod idle;

#[path = "owner_input_settled_front_tests.rs"]
mod settled_front;

#[path = "owner_input_stop_gate_tests.rs"]
mod stop_gate;

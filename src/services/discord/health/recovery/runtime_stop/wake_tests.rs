use std::sync::{Arc, Mutex};

use poise::serenity_prelude::{ChannelId, MessageId, UserId};

use super::super::stop_judgement::judged_finish_tests::{claude, force_kill, run};
use crate::services::discord;
use crate::services::discord::health::test_support::WakeHook;
use crate::services::discord::queue_io::cancel_backstop_test_support as support;
use crate::services::discord::queue_io::input_owner::admission::{AdmissionTicket, admit};
use crate::services::provider::CancelToken;
use crate::services::turn_orchestrator::{ChannelMailboxRegistry, PendingQueueItem};
use crate::test_support::wait::{WAIT_CAP, await_within};

/// Whether the channel's queue has an owner, and whether the legacy queue also holds a backlog.
#[derive(Clone, Copy, Debug)]
struct Case {
    owned: bool,
    legacy_backlog: bool,
}

#[test]
fn a_stop_fallback_resumes_the_waiting_input_once_after_its_cleanup() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let cases = [
        (
            7_753_110,
            Case {
                owned: true,
                legacy_backlog: false,
            },
        ),
        (
            7_753_120,
            Case {
                owned: true,
                legacy_backlog: true,
            },
        ),
        (
            7_753_130,
            Case {
                owned: false,
                legacy_backlog: true,
            },
        ),
    ];
    for (id, case) in cases {
        run(async move {
            let shared = discord::make_shared_data_for_tests();
            let channel = ChannelId::new(id);
            let judged = Arc::new(CancelToken::new());
            let user_msg = MessageId::new(id + 1);
            let start = discord::mailbox_try_start_turn;
            assert!(start(&shared, channel, judged, UserId::new(7), user_msg).await);
            crate::services::discord::health::test_support::seed_runtime_session(&shared, channel)
                .await;
            let mailbox = shared.mailbox(channel);
            if case.legacy_backlog {
                let queued = ChannelMailboxRegistry::queued_for_test(id + 7);
                let persistence = discord::queue_persistence_context(&shared, &claude(), channel);
                mailbox.replace_queue(vec![queued], persistence).await;
            }
            if case.owned {
                let dir = discord::runtime_store::discord_pending_queue_root().unwrap();
                let file = dir.join(format!("claude/stop-wake/{id}.json"));
                mailbox.v2_adopt(file, "stop-wake".into()).await.unwrap();
                let front: PendingQueueItem = serde_json::from_value(serde_json::json!({
                    "author_id": 7, "message_id": id + 3, "channel_id": id,
                    "source_message_ids": [id + 3], "queued_generation": 1, "text": "held front"}))
                .unwrap();
                let _ = admit(&mailbox, &front, AdmissionTicket::new()).await;
            }
            let wakes = Arc::new(Mutex::new(0));
            let seen = wakes.clone();
            let hook = Arc::new(move || *seen.lock().unwrap() += 1);
            support::set_owner_wake_for_tests(channel, Some(hook));
            let _unhook = WakeHook(channel);
            let completion = support::KickoffCompletion::install(channel);
            let kicks = Arc::new(Mutex::new(Vec::new()));
            let recorded = kicks.clone();
            let kickoff = discord::queue_io::set_idle_queue_kick_hook_for_tests(Arc::new(
                move |_, _, at, reason| {
                    if at == channel {
                        recorded.lock().unwrap().push(reason);
                    }
                    Box::pin(async { None })
                },
            ));
            let mut events =
                discord::turn_completion_events::subscribe_turn_completion_events(&shared);

            let result = force_kill(&shared, channel).await;
            assert_eq!(
                result.lifecycle_path, "runtime-fallback",
                "{case:?}: the judged turn was stopped"
            );

            // Only an emptied bus ends the count; a lagged or closed one could hide an event.
            let mut eligible = 0;
            loop {
                match events.try_recv() {
                    Ok(event) => {
                        eligible +=
                            usize::from(event.channel_id == channel && event.queue_is_eligible());
                    }
                    Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
                    Err(other) => panic!("{case:?}: completion bus unreadable: {other:?}"),
                }
            }
            assert_eq!(eligible, 0, "{case:?}: the token release wakes no queue");
            await_within(completion.processed(0, WAIT_CAP), WAIT_CAP).await;
            assert_eq!(
                completion.started_requests(),
                1,
                "{case:?}: one release request"
            );
            drop(kickoff);
            if case.owned {
                assert!(kicks.lock().unwrap().is_empty());
                assert_eq!(*wakes.lock().unwrap(), 1, "{case:?}: one owner wake");
            } else {
                assert_eq!(*wakes.lock().unwrap(), 0, "{case:?}: no owner to wake");
                assert_eq!(
                    *kicks.lock().unwrap(),
                    ["runtime_stop_fallback"],
                    "{case:?}: one legacy kickoff after cleanup"
                );
                let depth = discord::mailbox_snapshot(&shared, channel)
                    .await
                    .queue_depth();
                assert_eq!(depth, 1, "{case:?}: and its queued input");
            }
        });
    }
}

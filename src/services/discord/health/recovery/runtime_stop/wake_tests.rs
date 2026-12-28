use std::sync::{Arc, Mutex};

use crate::domain::ids::{ChannelId, MessageId, UserId};

use super::super::stop_judgement::judged_finish_tests::{claude, force_kill, run};
use crate::services::discord;
use crate::services::discord::queue_io::cancel_backstop_test_support as support;
use crate::services::discord::queue_io::input_owner::admission::{AdmissionTicket, admit};
use crate::services::provider::CancelToken;
use crate::services::turn_orchestrator::PendingQueueItem;
use crate::test_support::wait::{WAIT_CAP, await_within};

struct WakeHook(ChannelId);

impl Drop for WakeHook {
    fn drop(&mut self) {
        support::set_owner_wake_for_tests(self.0, None);
    }
}

#[test]
fn a_stop_fallback_resumes_the_waiting_input_once_after_its_cleanup() {
    let cases = [(7_753_110, 1usize), (7_753_120, 2), (7_753_130, 0)];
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
            let residual = if case == 0 {
                let path = crate::services::turn_orchestrator::pending_queue_file_path(
                    &claude(),
                    &shared.token_hash,
                    channel,
                )
                .unwrap()
                .with_extension("dispatch");
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, b"residual V1 marker").unwrap();
                Some(path)
            } else {
                mailbox
                    .v2_ensure_channel(&shared.queue_persistence_context(&claude()), channel)
                    .await
                    .unwrap();
                for original in (id + 3)..(id + 3 + case as u64) {
                    let front: PendingQueueItem = serde_json::from_value(serde_json::json!({
                        "author_id": 7, "message_id": original, "channel_id": id,
                        "source_message_ids": [original], "queued_generation": 1, "text": "held front"
                    })).unwrap();
                    assert!(matches!(
                        admit(&mailbox, &front, AdmissionTicket::new()).await,
                        discord::queue_io::input_owner::admission::Admission::Accepted(_)
                    ));
                }
                None
            };
            let wakes = Arc::new(Mutex::new(0));
            let seen = wakes.clone();
            let hook = Arc::new(move || *seen.lock().unwrap() += 1);
            support::set_owner_wake_for_tests(channel, Some(hook));
            let _unhook = WakeHook(channel);
            let completion = support::KickoffCompletion::install(channel);
            let mut events =
                discord::turn_completion_events::subscribe_turn_completion_events(&shared);

            let result = force_kill(&shared, channel).await;
            assert_eq!(
                result.lifecycle_path, "runtime-fallback",
                "{case:?}: the judged turn was stopped"
            );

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
            assert_eq!(
                *wakes.lock().unwrap(),
                usize::from(case > 0),
                "{case:?}: exactly one owner wake, or no owner"
            );
            if let Some(path) = residual {
                assert_eq!(std::fs::read(path).unwrap(), b"residual V1 marker");
                assert!(mailbox.snapshot().await.v2_queue.is_none());
            } else {
                let originals = mailbox
                    .v2_request(|slot| {
                        Ok(slot
                            .as_ref()
                            .unwrap()
                            .snapshot
                            .items
                            .iter()
                            .map(|item| item.message_id)
                            .collect::<Vec<_>>())
                    })
                    .await
                    .unwrap();
                assert_eq!(
                    originals,
                    ((id + 3)..(id + 3 + case as u64)).collect::<Vec<_>>()
                );
            }
        });
    }
}

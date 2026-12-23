use super::*;
use crate::config::TestRuntimeRootGuard;
use crate::services::discord::queue_io::input_owner::admission::{AdmissionTicket, admit};
use crate::services::discord::runtime_store::discord_pending_queue_root;
use crate::services::turn_orchestrator::{ChannelMailboxRegistry, PendingQueueItem};
use poise::serenity_prelude::ChannelId;
use serde_json::json;

fn original(channel: u64, text: &str) -> PendingQueueItem {
    let id = 8_000_000_000_000_004_000 + channel % 1000;
    serde_json::from_value(json!({"author_id":7,"message_id":id,"channel_id":channel,
        "source_message_ids":[id],"queued_generation":1,"text":text}))
    .unwrap()
}

/// An adopted owner on `channel` holding one admitted original under a fresh ticket.
async fn admitted(
    registry: &ChannelMailboxRegistry,
    channel: u64,
    text: &str,
) -> (ChannelMailboxHandle, AdmissionTicket, PendingQueueItem) {
    let dir = discord_pending_queue_root()
        .unwrap()
        .join("claude/input-owner-pump");
    std::fs::create_dir_all(&dir).unwrap();
    let handle = registry.handle(ChannelId::new(channel));
    let path = dir.join(format!("{channel}.json"));
    handle.v2_adopt(path, "input-owner".into()).await.unwrap();
    let (ticket, item) = (AdmissionTicket::new(), original(channel, text));
    let admission = admit(&handle, &item, ticket.clone()).await;
    assert!(matches!(
        admission,
        super::super::admission::Admission::Accepted(_)
    ));
    (handle, ticket, item)
}

/// A Herdr target, so the scope reads no tmux pane; `pane` names the physical writer.
fn prepared(nonce: &str, pane: &str, frame: &str, sources: &[&str]) -> PreparedPayload {
    PreparedPayload {
        frame: frame.into(),
        sources: sources.iter().map(|s| s.to_string()).collect(),
        attempt: json!({"nonce":nonce,"provider":"claude",
            "target":{"host":"herdr","owner":pane,"root":"/pump","execution_nonce":nonce},
            "source":{"kind":"pre_source","expected_session_id":null,
                "expected_transcript":null,"binding_watermark":null}}),
    }
}

fn clock() -> Clock {
    Arc::new(|| 10_000)
}

/// Two owners writing one pane take turns and both deliver; on another pane they overlap.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn same_target_attempts_run_one_at_a_time_and_other_targets_overlap() {
    use std::time::Duration;

    let _root = TestRuntimeRootGuard::new();
    let registry = ChannelMailboxRegistry::default();
    for (same, channels) in [
        (true, [7_272_482, 7_272_483]),
        (false, [7_272_484, 7_272_485]),
    ] {
        let (a, ..) = admitted(&registry, channels[0], "first").await;
        let (b, ..) = admitted(&registry, channels[1], "second").await;
        let running = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let overlapped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let leaf = || -> Leaf {
            let (running, overlapped) = (running.clone(), overlapped.clone());
            Box::new(move |_| {
                use std::sync::atomic::Ordering::SeqCst;
                if running.fetch_add(1, SeqCst) > 0 {
                    overlapped.store(true, SeqCst);
                }
                let deadline = std::time::Instant::now() + Duration::from_millis(600);
                while std::time::Instant::now() < deadline && !overlapped.load(SeqCst) {
                    std::thread::sleep(Duration::from_millis(10));
                }
                running.fetch_sub(1, SeqCst);
                Ok(Completion::Submitted)
            })
        };
        let pane_b = if same { "pane-shared" } else { "pane-other" };
        let (first, second) = tokio::join!(
            submit(
                &a,
                prepared(&format!("lane{same}a"), "pane-shared", "first", &["a"]),
                clock(),
                leaf()
            ),
            submit(
                &b,
                prepared(&format!("lane{same}b"), pane_b, "second", &["b"]),
                clock(),
                leaf()
            ),
        );
        let submitted = Ok(Completion::Submitted);
        assert_eq!(
            (first, second),
            (submitted.clone(), submitted),
            "same={same}"
        );
        assert_eq!(
            overlapped.load(std::sync::atomic::Ordering::SeqCst),
            !same,
            "same={same}"
        );
    }
}

pub async fn physical_writer_refusals() -> (Failure, Failure) {
    use super::super::refusal::{Cause, NoKey};
    use crate::services::claude_tui::owner_input as scope;

    let _root = TestRuntimeRootGuard::with_isolated_config();
    let registry = ChannelMailboxRegistry::default();
    let (first, ..) = admitted(&registry, 7_272_486, "first").await;
    let (second, _, item) = admitted(&registry, 7_272_487, "second").await;
    reserve(
        &first,
        None,
        prepared("lock-a", "logical-a", "first", &[]),
        json!({}),
    )
    .await
    .unwrap();
    let lease = first
        .v2_request(|slot| {
            let owner = slot.as_mut().unwrap();
            let key = owner.active_attempt()?;
            let mut lease = owner.arm_bootstrap(&key, 10_000)?.consume(&key)?;
            lease.add_physical("herdr:shared-physical-9101".into())?;
            Ok(lease)
        })
        .await
        .unwrap();
    let leaf: Leaf = Box::new(|_| {
        scope::bind_writer("shared-physical-9101")?;
        match scope::ready_payload() {
            Err(scope::ReadyRefusal::Lease(_)) => Ok(Completion::Held(NoKey::new(
                Cause::WriterBusy,
                "LockContended",
            ))),
            other => panic!("expected physical lease contention, got {other:?}"),
        }
    });
    let result = submit(
        &second,
        prepared("lock-b", "logical-b", "second", &[]),
        clock(),
        leaf,
    )
    .await
    .unwrap();
    let (third, ..) = admitted(&registry, 7_272_488, "third").await;
    let bootstrap = submit(
        &third,
        prepared("lock-c", "logical-a", "third", &[]),
        clock(),
        Box::new(|_| Ok(Completion::Submitted)),
    )
    .await
    .unwrap_err();
    drop(lease);
    let reserved = third.v2_request(|slot| Ok(slot.as_ref().unwrap().active_attempt().is_ok()));
    assert!(
        !reserved.await.unwrap(),
        "a refused attempt leaves the front"
    );
    let state = second
        .v2_request(|slot| slot.as_ref().unwrap().json())
        .await
        .unwrap();
    assert!(state["head_injection"].is_null());
    assert_eq!(state["items"][0]["message_id"], item.message_id);
    assert_eq!(state["items"][0]["text"], item.text);
    (result.for_handoff().unwrap_err(), bootstrap)
}

#[tokio::test]
async fn a_busy_physical_writer_preserves_the_typed_hold_without_a_key() {
    use super::super::ingress::Hold;
    use super::super::refusal::{Cause, Refusal};

    let (leaf, bootstrap) = physical_writer_refusals().await;
    for (failure, cause) in [
        (leaf, Cause::WriterBusy),
        (bootstrap, Cause::PhysicalWriterBusy),
    ] {
        assert_eq!(failure.proof(), Refusal::BeforeKey(cause));
        assert_eq!(
            Hold::from_refusal(failure.proof()),
            Some(Hold::ScreenContention)
        );
    }
}

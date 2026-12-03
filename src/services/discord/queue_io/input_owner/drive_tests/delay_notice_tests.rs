//! #8459 DoD 2: a held front's delay notices update one message and never repeat a stage.
use super::*;
use crate::services::discord::queue_io::input_owner::delay_notice::{DelayNotice, Request, Sender};
use poise::serenity_prelude::MessageId;
use std::pin::Pin;

type Answer = Pin<Box<dyn Future<Output = Result<Option<MessageId>, String>> + Send>>;

/// A delay notice sender that records each request and answers the `n`-th one from `answer`.
fn recorded(
    answer: impl Fn(usize) -> Answer + Send + Sync + 'static,
) -> (DelayNotice, Arc<Mutex<Vec<Request>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = calls.clone();
    let send: Sender = Arc::new(move |request| {
        let n = {
            let mut seen = seen.lock().unwrap();
            seen.push(request);
            seen.len() - 1
        };
        answer(n)
    });
    (DelayNotice::new(send), calls)
}

fn answered(answer: Result<Option<u64>, String>) -> Answer {
    Box::pin(async move { answer.map(|id| id.map(MessageId::new)) })
}

/// Sleeps until `ms` after `start` on the channel's pinned owner clock.
async fn at(channel: u64, start: u64, ms: u64) {
    let now = super::super::test_clock::now(channel).unwrap();
    tokio::time::sleep(Duration::from_millis((start + ms).saturating_sub(now))).await;
}

/// A drive whose granted front stays in its first leaf, the owner clock pinned at `start`.
async fn waiting_drive(
    registry: &ChannelMailboxRegistry,
    channel: u64,
    start: u64,
    notice: DelayNotice,
) -> (Arc<Drive>, ChannelMailboxHandle) {
    let mailbox = owner(registry, channel, 1).await;
    super::super::test_clock::pin(channel, start);
    let drive = Arc::new(Drive {
        mailbox: mailbox.clone(),
        channel,
        handoff: Arc::new(|_| Box::pin(std::future::pending::<Result<(), String>>())),
        settled: None,
        notice: Some(notice),
    });
    (drive, mailbox)
}

fn posts(calls: &Mutex<Vec<Request>>) -> Vec<String> {
    let calls = calls.lock().unwrap();
    let ids = calls.iter().filter_map(|request| match request {
        Request::Post { semantic_id, .. } => Some(semantic_id.clone()),
        Request::Patch { .. } => None,
    });
    ids.collect()
}

fn patches(calls: &Mutex<Vec<Request>>) -> Vec<u64> {
    let calls = calls.lock().unwrap();
    let ids = calls.iter().filter_map(|request| match request {
        Request::Patch { message, .. } => Some(*message),
        Request::Post { .. } => None,
    });
    ids.collect()
}

/// One reply at 30 s, one edit at 2 min on the owner's due during the leaf; passes, skips,
/// failures and a slow first post never repeat a stage or post twice.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn delay_notices_update_one_message_and_never_repeat_a_stage() {
    let _root = TestRuntimeRootGuard::new();
    let registry = ChannelMailboxRegistry::default();
    let start = NOTICE_START;

    // A cold leaf re-entered for an episode that began 10 s before this grant.
    let channel = 7_272_791;
    let _on = owner_input::force_pre_key_hold_for_test(channel);
    let (notice, calls) = recorded(|_| answered(Ok(Some(900))));
    let (drive, mailbox) = waiting_drive(&registry, channel, start, notice).await;
    let held = mailbox.v2_request(move |slot| {
        let owner = slot.as_mut().ok_or("no owner")?;
        let front = owner.front().ok_or("no front")?;
        owner.hold_readiness(&front, "idle_evidence_pending", start - 10_000)?;
        Ok(())
    });
    held.await.unwrap();
    wake(drive.clone());
    at(channel, start, 19_900).await;
    assert!(calls.lock().unwrap().is_empty());
    at(channel, start, 20_100).await;
    let episode = start - 10_000;
    assert_eq!(posts(&calls), [format!("{episode}:1")]);
    {
        let calls = calls.lock().unwrap();
        let Request::Post {
            reply_to, content, ..
        } = &calls[0]
        else {
            panic!("{calls:?}");
        };
        assert_eq!(*reply_to, Some(original(channel, 0).message_id));
        assert!(content.contains("맨 앞에서 기다리고"), "{content}");
        assert!(crate::services::discord::queue_io::retained_notice::is_non_turn(content));
    }
    at(channel, start, 110_100).await;
    assert_eq!(patches(&calls), [900]);
    {
        let calls = calls.lock().unwrap();
        let Request::Patch { content, .. } = &calls[1] else {
            panic!("{calls:?}");
        };
        assert!(
            content.contains("2분째") && content.contains("취소"),
            "{content}"
        );
        assert!(
            !content.contains("10분") && !content.contains("보관"),
            "{content}"
        );
    }
    for _ in 0..5 {
        wake(drive.clone());
    }
    at(channel, start, 1_200_000).await;
    assert_eq!(calls.lock().unwrap().len(), 2, "no stage twice");

    // The first post is slow: its retries are skipped in flight and stage 2 waits for its answer.
    let channel = 7_272_792;
    let _on = owner_input::force_pre_key_hold_for_test(channel);
    let (release, slow) = tokio::sync::oneshot::channel::<()>();
    let slow = Mutex::new(Some(slow));
    let (notice, calls) = recorded(move |n| match slow.lock().unwrap().take() {
        Some(slow) if n == 0 => Box::pin(async move {
            let _ = slow.await;
            Ok(Some(MessageId::new(901)))
        }) as Answer,
        _ => answered(Ok(None)),
    });
    let (drive, _mailbox) = waiting_drive(&registry, channel, start, notice).await;
    wake(drive.clone());
    at(channel, start, 30_100).await;
    assert_eq!(posts(&calls).len(), 1);
    at(channel, start, 125_000).await;
    let first = format!("{start}:1");
    assert_eq!(
        posts(&calls),
        vec![first.clone(); 5],
        "one nonce, retried at 45/60/80/120 s"
    );
    assert!(
        patches(&calls).is_empty(),
        "stage 2 is not claimed while stage 1 is open"
    );
    release.send(()).unwrap();
    at(channel, start, 125_100).await;
    assert_eq!(
        patches(&calls),
        [901],
        "edited right after the first answer"
    );
    at(channel, start, 1_200_000).await;
    assert_eq!((posts(&calls).len(), patches(&calls).len()), (5, 1));

    // A failed post and a failed edit are each sent again, the same request, at their retry due.
    let channel = 7_272_793;
    let _on = owner_input::force_pre_key_hold_for_test(channel);
    let (notice, calls) = recorded(|n| match n {
        0 | 2 => answered(Err("transient".into())),
        _ => answered(Ok(Some(902))),
    });
    let (drive, _mailbox) = waiting_drive(&registry, channel, start, notice).await;
    wake(drive.clone());
    at(channel, start, 44_900).await;
    assert_eq!(posts(&calls).len(), 1);
    at(channel, start, 45_100).await;
    assert_eq!(posts(&calls), vec![format!("{start}:1"); 2]);
    at(channel, start, 134_900).await;
    assert_eq!(patches(&calls), [902]);
    at(channel, start, 135_100).await;
    assert_eq!(patches(&calls), [902, 902]);
    at(channel, start, 1_200_000).await;
    assert_eq!(calls.lock().unwrap().len(), 4);

    // A tick whose commit fails is tried again 5 s later, not at once for its past due.
    let channel = 7_272_794;
    let _on = owner_input::force_pre_key_hold_for_test(channel);
    let (notice, calls) = recorded(|_| answered(Ok(Some(903))));
    let (drive, mailbox) = waiting_drive(&registry, channel, start, notice).await;
    wake(drive.clone());
    at(channel, start, 29_000).await;
    use crate::services::turn_orchestrator::queued_head::v2::Fault;
    let fault = |fault: Fault| {
        mailbox.v2_request(move |slot| {
            slot.as_mut().ok_or("no owner")?.fault = fault;
            Ok(())
        })
    };
    fault(Fault::Before).await.unwrap();
    at(channel, start, 31_000).await;
    fault(Fault::None).await.unwrap();
    at(channel, start, 34_900).await;
    assert!(calls.lock().unwrap().is_empty(), "no retry before 5 s");
    at(channel, start, 35_100).await;
    assert_eq!(posts(&calls), [format!("{start}:1")]);
}

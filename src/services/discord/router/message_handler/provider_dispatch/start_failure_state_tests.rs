use super::*;
use crate::services::discord::inflight::InflightTurnState;
use crate::services::discord::queue_io::cancel_backstop_test_support as counted;
use crate::services::discord::queue_io::input_owner::drive::claim_turn;
use crate::services::turn_orchestrator::QueuePersistenceContext;
use poise::serenity_prelude::{ChannelId, MessageId, UserId};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[path = "handoff_retry_tests.rs"]
mod handoff_retry;

struct Scope(ChannelId);
impl Drop for Scope {
    fn drop(&mut self) {
        counted::set_owner_wake_for_tests(self.0, None);
        *FACTS.lock().unwrap() = None;
    }
}
async fn scenario(token_first: bool, handoff: bool) {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let mut shared = crate::services::discord::make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Claude;
    let channel = ChannelId::new(match (token_first, handoff) {
        (true, false) => 7787951,
        (false, false) => 7787952,
        (true, true) => 7787961,
        (false, true) => 7787962,
    });
    let message = 7787001;
    let mailbox = shared.mailbox(channel);
    let queue = crate::services::discord::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join("claude")
        .join(&shared.token_hash)
        .join(format!("{channel}.json"));
    mailbox
        .v2_adopt(queue, shared.token_hash.clone())
        .await
        .unwrap();
    let item:PendingQueueItem=serde_json::from_value(json!({"author_id":7,"message_id":message,"channel_id":channel.get(),"queued_generation":1,"text":"exact original"})).unwrap();
    mailbox
        .v2_admit_ticket(item, "start-facts".into())
        .await
        .unwrap();
    let front = mailbox
        .v2_request(|slot| {
            let owner = slot.as_mut().ok_or("owner")?;
            let front = owner.front().ok_or("front")?;
            owner.grant_front(&front)?;
            Ok(front)
        })
        .await
        .unwrap();
    if handoff {
        let original = front.clone();
        mailbox
            .v2_request(move |slot| {
                let owner = slot.as_mut().unwrap();
                let journal = owner.begin_handoff(&original, "owned".into(), "key".into())?;
                owner.handoff_ended(&journal.id).map(drop)
            })
            .await
            .unwrap();
    }
    let claim = claim_turn(&mailbox, message, &front)
        .await
        .unwrap()
        .unwrap();
    let token = Arc::new(CancelToken::new());
    let persistence = QueuePersistenceContext::new(&ProviderKind::Claude, &shared.token_hash, None);
    assert!(
        mailbox
            .try_start_owner_front((token.clone(), UserId::new(7)), front, persistence.clone())
            .await
            .started
    );
    let mut row = InflightTurnState::new(
        ProviderKind::Claude,
        channel.get(),
        Some("fact-fixture".into()),
        7,
        message,
        900001,
        "original".into(),
        None,
        None,
        None,
        None,
        0,
    );
    row.turn_nonce = token.turn_nonce().map(str::to_string);
    let path = crate::services::discord::runtime_store::discord_inflight_root()
        .unwrap()
        .join("claude")
        .join(format!("{channel}.json"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::to_vec(&row).unwrap()).unwrap();
    let watch = row_removed::watch(&ProviderKind::Claude, channel.get())
        .unwrap()
        .unwrap();
    let wakes = Arc::new(AtomicUsize::new(0));
    let count = wakes.clone();
    let (wake, mut woke) = tokio::sync::mpsc::unbounded_channel();
    counted::set_owner_wake_for_tests(
        channel,
        Some(Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
            let _ = wake.send(());
        })),
    );
    let (facts, mut observed) = tokio::sync::mpsc::unbounded_channel();
    *FACTS.lock().unwrap() = Some((channel.get(), facts));
    let _scope = Scope(channel);
    assert!(
        Failure::claimed(&mailbox, &claim)
            .commit(
                Kind::Opaque,
                "unreadable row".into(),
                Ok(None),
                Some(shared.clone()),
                channel,
                Some(token.clone())
            )
            .await
            .is_err(),
        "a wrapper without fresh row proof cannot count or wake"
    );
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
    assert_eq!(
        Failure::claimed(&mailbox, &claim)
            .commit(
                Kind::Opaque,
                "failure".into(),
                Ok(Some(watch)),
                Some(shared.clone()),
                channel,
                Some(token.clone())
            )
            .await
            .unwrap(),
        Some(false)
    );
    let wrong = mailbox
        .finish_turn_if_matches_episode_started_before(
            MessageId::new(message),
            Some("other-birth".into()),
            Instant::now(),
            persistence.clone(),
        )
        .await;
    assert!(wrong.removed_token.is_none());
    assert!(Arc::ptr_eq(
        &mailbox.cancel_token().await.unwrap().unwrap(),
        &token
    ));
    if token_first {
        assert!(
            mailbox
                .finish_turn_if_matches_episode_started_before(
                    MessageId::new(message),
                    token.turn_nonce().map(str::to_string),
                    Instant::now(),
                    persistence.clone()
                )
                .await
                .removed_token
                .is_some()
        );
    } else {
        assert_eq!(
            crate::services::discord::policy_op::remove_row(&path),
            crate::services::discord::policy_op::RemoveOutcome::Removed
        );
    }
    let wanted = if token_first {
        "token_released"
    } else {
        "row_removed"
    };
    loop {
        let (nonce, fact) = tokio::time::timeout(Duration::from_secs(10), observed.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(Some(nonce.as_str()), token.turn_nonce());
        if fact == wanted {
            break;
        }
    }
    if handoff {
        tokio::time::sleep(Duration::from_secs(3)).await;
        let deadline = mailbox
            .v2_request(|slot| Ok(slot.as_ref().unwrap().handoff().unwrap().retry_after_ms))
            .await
            .unwrap();
        assert!(deadline <= chrono::Utc::now().timestamp_millis().max(0) as u64);
    }
    assert!(
        mailbox
            .v2_request(|slot| Ok(slot.as_ref().ok_or("owner")?.front().is_none()))
            .await
            .unwrap(),
        "one fact never clears closing"
    );
    assert_eq!(wakes.load(Ordering::SeqCst), 0, "one fact never wakes");
    if token_first {
        assert!(path.exists());
        assert_eq!(
            crate::services::discord::policy_op::remove_row(&path),
            crate::services::discord::policy_op::RemoveOutcome::Removed
        );
    } else {
        assert!(mailbox.has_active_turn().await.unwrap());
        assert!(
            mailbox
                .finish_turn_if_matches_episode_started_before(
                    MessageId::new(message),
                    token.turn_nonce().map(str::to_string),
                    Instant::now(),
                    persistence
                )
                .await
                .removed_token
                .is_some()
        );
    }
    tokio::time::timeout(Duration::from_secs(10), woke.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert_eq!(
        crate::services::discord::policy_op::remove_row(&path),
        crate::services::discord::policy_op::RemoveOutcome::Missing
    );
    assert!(
        mailbox
            .v2_request(|slot| Ok(slot.as_ref().ok_or("owner")?.front().is_some()))
            .await
            .unwrap()
    );
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
}
#[tokio::test]
async fn handoff_elapsed_deadline_waits_for_row_removal_after_token_release() {
    scenario(true, true).await;
}

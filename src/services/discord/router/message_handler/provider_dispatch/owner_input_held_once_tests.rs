//! #8458: a person's refused front owes its hold-notice candidate and handback marker once per
//! hold, however often the owner drive re-judges it; A→B→A is a new hold each time.
use super::*;
use crate::services::discord::queue_io::input_owner::drive;
use crate::test_support::wait::{WAIT_CAP, await_within};
use std::sync::atomic::{AtomicUsize, Ordering};

#[tokio::test]
async fn re_judging_one_hold_reaches_its_notice_and_marker_once() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = 8_458_301;
    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(channel));
    let dir = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
    let path = dir.join(format!("codex/held-once/{channel}.json"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    mailbox.v2_adopt(path, "input-owner".into()).await.unwrap();
    let original: PendingQueueItem = serde_json::from_value(json!({"author_id":7,
        "message_id":channel,"channel_id":channel,"source_message_ids":[channel],
        "queued_generation":1,"text":"held person input"}))
    .unwrap();
    let admitted = admit(&mailbox, &original, AdmissionTicket::new()).await;
    assert!(matches!(
        admitted,
        crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
    ));

    // Five looks under one Modal hold whose detail changes each time, then CopyMode, then Modal.
    const HOLDS: [&str; 7] = [
        "Modal: /tmp/pane-a 1",
        "Modal: /tmp/pane-b 2",
        "Modal: /tmp/pane-c 3",
        "Modal: /tmp/pane-d 4",
        "Modal: /tmp/pane-e 5",
        "CopyMode",
        "Modal",
    ];
    let looks = Arc::new(AtomicUsize::new(0));
    let (seen, held) = (looks.clone(), mailbox.clone());
    let idle: Handoff = Arc::new(move |front: Front| {
        let (look, held) = (seen.fetch_add(1, Ordering::SeqCst), held.clone());
        Box::pin(async move {
            let hold = held.v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front));
            hold.await.unwrap();
            Err(format!("NotSent({:?})", HOLDS[look]))
        })
    });
    let shared = crate::services::discord::make_shared_data_for_tests();
    let at = (ProviderKind::Codex, channel);
    let drive = owner_drive((mailbox.clone(), None), at, idle, Some(shared));
    for look in 1..=HOLDS.len() {
        drive::wake(drive.clone());
        let reached = async {
            while looks.load(Ordering::SeqCst) < look {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        await_within(reached, WAIT_CAP).await;
    }
    // The last look is a new hold: once its effects ran, every earlier look's had.
    let settled = async {
        while held_effects::spy::seen(channel).1 < 3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    await_within(settled, WAIT_CAP).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(looks.load(Ordering::SeqCst), HOLDS.len());
    assert_eq!(
        held_effects::spy::seen(channel),
        (3, 3),
        "one notice candidate and marker per hold: Modal, CopyMode, Modal again"
    );
}

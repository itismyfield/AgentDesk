//! A person's refused front owes its hold-notice candidate and handback marker once per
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
    mailbox
        .v2_adopt(path.clone(), "input-owner".into())
        .await
        .unwrap();
    let original: PendingQueueItem = serde_json::from_value(json!({"author_id":7,
        "message_id":channel,"channel_id":channel,"source_message_ids":[channel],
        "queued_generation":1,"text":"held person input"}))
    .unwrap();
    let admitted = admit(&mailbox, &original, AdmissionTicket::new()).await;
    assert!(matches!(
        admitted,
        crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
    ));

    // Five looks under one Modal hold whose detail changes, CopyMode, Modal, then a repeat whose
    // reach proves every earlier look settled.
    const HOLDS: [&str; 8] = [
        "Modal: /tmp/pane-a 1",
        "Modal: /tmp/pane-b 2",
        "Modal: /tmp/pane-c 3",
        "Modal: /tmp/pane-d 4",
        "Modal: /tmp/pane-e 5",
        "CopyMode",
        "Modal",
        "Modal: /tmp/pane-f 6",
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
    let (mut stored, mut rest) = (Vec::new(), None);
    for look in 1..=HOLDS.len() {
        // The first notice fails to post (no REST client); later looks have one to post with.
        if look == 2 {
            let mock = crate::services::discord::shared_state::test_rest::recording_mock;
            rest = Some(mock(8_458_301_000, channel).await);
        }
        drive::wake(drive.clone());
        let reached = async {
            while looks.load(Ordering::SeqCst) < look {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        await_within(reached, WAIT_CAP).await;
        stored.push(fs::read(&path).unwrap());
    }
    assert_eq!(
        held_effects::spy::seen(channel),
        (3, 3),
        "one notice candidate and marker per hold: Modal, CopyMode, Modal again"
    );
    // Re-judging the first hold rewrote nothing the owner keeps durably.
    assert!(stored[1..=5].windows(2).all(|w| w[0] == w[1]));
    let requests = rest.unwrap().0.lock().unwrap().clone();
    let count = |method: &str| requests.iter().filter(|(m, _)| m == method).count();
    assert_eq!(
        count("POST"),
        0,
        "a failed notice is not posted again: {requests:?}"
    );
    assert!(
        count("PUT") <= 1,
        "at most one marker reaction: {requests:?}"
    );
    let state = mailbox.v2_request(|slot| slot.as_ref().unwrap().json());
    let state = state.await.unwrap();
    assert_eq!(state["items"][0]["queue_notice_claimed"], true, "{state}");
}

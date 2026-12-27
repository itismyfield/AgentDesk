use crate::services::discord::queue_io::input_owner::{
    admission::{Admission, AdmissionTicket, admit},
    effect::{Completion, PreparedPayload},
    pump,
};
use crate::services::tui_input::human_frame::history::v2::native::{Episode, Intent};
use crate::services::turn_orchestrator::{ChannelMailboxRegistry, PendingQueueItem};
use poise::serenity_prelude::ChannelId;
use serde_json::json;
use std::sync::Arc;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_8148_b1_invalid_primary_is_not_sent_and_boot_keeps_the_original() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let base = _root.path().join("runtime");
    std::fs::create_dir_all(&base).unwrap();
    let dir = tempfile::tempdir_in(base).unwrap();
    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(ChannelId::new(814814));
    let path = dir.path().join("held.json");
    mailbox
        .v2_adopt(path.clone(), "native-invalid".into())
        .await
        .unwrap();
    let id = 8000000000000814814_u64;
    let item: PendingQueueItem = serde_json::from_value(json!({
        "author_id":7, "message_id":id, "channel_id":814814,
        "source_message_ids":[id], "queued_generation":1, "text":"original"
    }))
    .unwrap();
    assert!(matches!(
        admit(&mailbox, &item, AdmissionTicket::new()).await,
        Admission::Accepted(_)
    ));
    let prepared = || PreparedPayload {
        frame: "original".into(),
        sources: vec![id.to_string()],
        attempt: json!({"nonce":"invalid-primary", "provider":"claude",
            "target":{"host":"herdr_core", "owner":"invalid-primary", "root":"/fixture", "execution_nonce":"birth"},
            "source":{"kind":"pre_source", "expected_session_id":null, "expected_transcript":null, "binding_watermark":null}}),
    };
    let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
    for (primary, nonce, generation) in [(id + 1, "foreign", 1), (id, "", 1), (id, "turn", 0)] {
        let intent = Intent::Primary(Episode {
            user_message_id: primary,
            turn_nonce: nonce.into(),
            generation,
            extra: Default::default(),
        });
        let sent = sent.clone();
        let result = pump::submit_native_front(
            &mailbox,
            None,
            prepared(),
            intent,
            Arc::new(|| 10_000),
            Box::new(move |_| {
                sent.send(()).unwrap();
                Ok(Completion::Submitted)
            }),
        )
        .await;
        assert!(
            matches!(result,Err(ref error) if error.proof().no_key()),
            "{result:?}"
        );
        assert!(received.try_recv().is_err(), "the first-key leaf never ran");
        let reserved =
            mailbox.v2_request(|slot| Ok(slot.as_ref().unwrap().active_attempt().is_ok()));
        assert!(!reserved.await.unwrap(), "{nonce} {generation}");
    }
    let next = ChannelMailboxRegistry::default();
    let restored = next.handle(ChannelId::new(814814));
    restored
        .v2_adopt(path, "native-invalid".into())
        .await
        .unwrap();
    let front = restored
        .v2_request(|slot| Ok(slot.as_ref().unwrap().front()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(front.1.message_id, id);
    assert_eq!(front.1.text, "original");
}

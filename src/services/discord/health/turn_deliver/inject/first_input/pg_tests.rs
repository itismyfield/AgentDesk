use super::*;
use crate::config::TestRuntimeRootGuard;
use crate::services::discord::health::turn_deliver::inject::queued_owner::{
    v2_effect, v2_effect_clock,
};
use crate::services::discord::health::turn_deliver::inject_codex_tests::QueuedCodex;
use crate::services::discord::queue_io::v2_cold_fixture_test_support::v2_cold_fixture;
use serde_json::json;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn completion_clock_keeps_retained_a_fence_without_touching_active_b_pg() {
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };
    let _root = TestRuntimeRootGuard::new();
    let f = QueuedCodex::new(7_272_415).await;
    let mailbox = f
        .shared
        .mailbox(poise::serenity_prelude::ChannelId::new(f.pane.channel));
    mailbox
        .v2_adopt(f.disk_path(), "completion-clock".into())
        .await
        .unwrap();
    let (key,original)=mailbox.v2_request(|s| {
        let owner=s.as_mut().unwrap();let original=serde_json::to_value(&owner.snapshot.items[0]).map_err(|e|e.to_string())?;
        let attempt=serde_json::from_value(json!({"nonce":"clock-a","provider":"codex","target":{"host":"tmux","owner":"clock-target","root":"/test","execution_nonce":"execution"},"source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,"binding_watermark":null}})).unwrap();
        let key=owner.reserve(attempt,serde_json::from_value(json!({"frame":"clock frame","digest":"clock","attribution":{}})).unwrap())?;
        Ok((serde_json::to_value(key).map_err(|e|e.to_string())?,original))
    }).await.unwrap();
    let clock = Arc::new(AtomicU64::new(1000));
    let read = clock.clone();
    let (entered, ready) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let handle = mailbox.clone();
    let task = tokio::spawn(async move {
        v2_effect_clock(
            &handle,
            1000,
            Arc::new(move || read.load(Ordering::SeqCst)),
            move |_| {
                entered.send(()).unwrap();
                wait.recv().unwrap();
                Ok(true)
            },
        )
        .await
    });
    ready.await.unwrap();
    mailbox.v2_request(|s| {let owner=s.as_mut().unwrap();owner.tick(31_000)?;
        let item=serde_json::from_value(json!({"author_id":7,"message_id":7272416,"channel_id":7272415,"source_message_ids":[7272416],"queued_generation":1,"text":"active B"})).unwrap();
        owner.enqueue_fixture(&item)?;let attempt=serde_json::from_value(json!({"nonce":"clock-b","provider":"codex","target":{"host":"tmux","owner":"clock-target","root":"/test","execution_nonce":"execution"},"source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,"binding_watermark":null}})).unwrap();
        owner.reserve(attempt,serde_json::from_value(json!({"frame":"B","digest":"B","attribution":{}})).unwrap())?;Ok(())}).await.unwrap();
    let completed = 1000 + 25 * 60 * 60 * 1000;
    clock.store(completed, Ordering::SeqCst);
    release.send(()).unwrap();
    assert_eq!(task.await.unwrap(), Ok(true));
    let snap = mailbox
        .v2_request(|s| s.as_ref().unwrap().json())
        .await
        .unwrap();
    assert_eq!(
        snap["terminal_identities"][0]["settled_at_ms"], completed,
        "settlement must read the completion clock, not ARM time"
    );
    assert_eq!(
        snap["head_injection"]["original"]["text"], "active B",
        "late A cannot settle active B"
    );
    mailbox
        .v2_request(move |s| {
            let owner = s.as_mut().unwrap();
            owner.tick(completed + 86_399_999)?;
            let item = serde_json::from_value(original.clone()).unwrap();
            assert!(
                !owner.enqueue_fixture(&item)?,
                "completion fence lasts a full day"
            );
            owner.tick(completed + 86_400_000)?;
            assert!(
                owner.enqueue_fixture(&serde_json::from_value(original).unwrap())?,
                "completion fence expires from actual settlement"
            );
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(key["attempt"]["nonce"], "clock-a");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_payload_refusal_proof_preserves_raw_without_becoming_restart_authority_pg() {
    use crate::services::discord::runtime_store::durable_probe::{Plan, Step, Watch};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let _root = TestRuntimeRootGuard::new();
    let fixture = QueuedCodex::new(7_272_425).await;
    let mailbox = fixture
        .shared
        .mailbox(poise::serenity_prelude::ChannelId::new(
            fixture.pane.channel,
        ));
    let path = fixture.disk_path().with_file_name("payload-refusal.json");
    let attempt = json!({"nonce":"payload-refusal","provider":"codex","target":{"host":"herdr","owner":"payload-refusal","root":"/test","execution_nonce":"execution"},"source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,"binding_watermark":null}});
    v2_cold_fixture(
        &mailbox,
        path.clone(),
        attempt.clone(),
        "original kept after refusal".into(),
        7272425,
    )
    .await
    .unwrap();
    let keys = Arc::new(AtomicUsize::new(0));
    let count = keys.clone();
    let disk = path.clone();
    let (key, outcome) = v2_cold_observed(&mailbox, 1, Arc::new(|| 90000), move |_| {
        let _watch = Watch::new(
            &disk,
            Plan {
                fail: vec![Step::ParentSync],
                ..Default::default()
            },
        );
        crate::services::claude_tui::owner_input::payload(|| {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    })
    .await
    .unwrap();
    assert_eq!(
        keys.load(Ordering::SeqCst),
        0,
        "failed payload commit authorizes no content I/O"
    );
    assert!(outcome.result.is_err());
    let proof = outcome
        .not_sent
        .expect("a live refusing gate proves no content was entered");
    mailbox
        .v2_request(move |s| {
            let owner = s.as_mut().unwrap();
            owner.recover()?;
            owner.retain_not_sent(
                &serde_json::from_value(key).map_err(|e| e.to_string())?,
                proof,
            )
        })
        .await
        .unwrap();
    let snap = mailbox
        .v2_request(|s| s.as_ref().unwrap().json())
        .await
        .unwrap();
    assert!(snap["head_injection"].is_null());
    assert_eq!(snap["retained_inputs"][0]["disposition"], "known_not_sent");
    assert_eq!(
        snap["retained_inputs"][0]["input"]["original"]["text"],
        "original kept after refusal"
    );
    mailbox
        .v2_adopt(path, "cold-scope-7272425".into())
        .await
        .unwrap();
    assert!(
        v2_effect(&mailbox, 100000, |_| panic!(
            "retained proof is not a replay permit"
        ))
        .await
        .is_err()
    );
    assert_eq!(keys.load(Ordering::SeqCst), 0);
    let other = fixture
        .shared
        .mailbox(poise::serenity_prelude::ChannelId::new(7272426));
    v2_cold_fixture(
        &other,
        fixture.disk_path().with_file_name("ambiguous-content.json"),
        attempt,
        "maybe sent".into(),
        7272426,
    )
    .await
    .unwrap();
    let (_, outcome) = v2_cold_observed(&other, 1, Arc::new(|| 90000), |_| {
        crate::services::claude_tui::owner_input::payload(|| {
            Err::<(), _>("ambiguous transport acknowledgement".into())
        })
    })
    .await
    .unwrap();
    assert!(outcome.result.is_err());
    assert!(
        outcome.not_sent.is_none(),
        "content entered before an error cannot become KnownNotSent"
    );
}

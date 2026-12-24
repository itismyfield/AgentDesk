//! Repeated synthetic starts retain one original and its provenance.
use super::super::routine::synthetic_original;
use super::*;
use crate::config::TestRuntimeRootGuard;
use crate::services::turn_orchestrator::{ChannelMailboxHandle, ChannelMailboxRegistry};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

fn drive(mailbox: &ChannelMailboxHandle, channel: u64, woken: Arc<AtomicUsize>) -> Arc<Drive> {
    let handoff: super::super::drive::Handoff = Arc::new(move |_| {
        woken.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err("left queued".into()) })
    });
    Arc::new(Drive {
        shutdown: None,
        notice: None,
        mailbox: mailbox.clone(),
        channel,
        handoff,
        settled: None,
    })
}

async fn items(mailbox: &ChannelMailboxHandle) -> usize {
    let snapshot = mailbox.v2_request(|s| s.as_ref().map_or(Ok(json!({})), |o| o.json()));
    snapshot.await.unwrap()["items"]
        .as_array()
        .map_or(0, Vec::len)
}

/// A headless start asked again for the same reservation names the same ticket and original, so
/// the owner holds it once with the provenance its caller resolved.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeated_headless_start_is_admitted_once_under_its_reservation() {
    let _root = TestRuntimeRootGuard::new();
    let registry = ChannelMailboxRegistry::default();
    let channel = 7_272_712;
    let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(channel));
    let dir = crate::services::discord::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join("claude/input-owner-start");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{channel}.json"));
    mailbox.v2_adopt(path, "input-owner".into()).await.unwrap();
    let generation = crate::services::discord::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "5").unwrap();
    let turn_id = format!("discord:{channel}:9100000000000000042");
    let woken = Arc::new(AtomicUsize::new(0));
    let mut tickets = Vec::new();
    let prompt = "  leading space\n\n  원문  \n";
    let origin_id = "routine:123:run:456";
    let mut provenance = HeadlessProvenance {
        owner: (1, "routine-runtime"),
        source: Some("routine-runtime"),
        metadata: Some(json!({"human_input":{"origin_id":origin_id}})),
        channel_hint: Some("adk-cc"),
        dm: Some(false),
    }
    .json(&turn_id);
    provenance["preserve_prompt_whitespace"] = true.into();
    for _ in 0..2 {
        let (original, ticket) = original(&mailbox, (&turn_id, channel, prompt), &mut provenance)
            .await
            .unwrap();
        assert_eq!(original.text, prompt);
        tickets.push(ticket.clone());
        let origin = (Execution::LocalTui, InputOrigin::HttpStart);
        let started = admit_synthetic(
            drive(&mailbox, channel, woken.clone()),
            origin,
            (&original, ticket),
            provenance.clone(),
            async { Ok(()) },
        );
        assert_eq!(started.await, Some(Intake::Accepted));
    }
    assert_eq!(tickets[0], tickets[1]);
    assert_eq!(
        items(&mailbox).await,
        1,
        "one admission for one reservation"
    );
    let (replayed, ticket) = original(&mailbox, (&turn_id, channel, prompt), &mut provenance)
        .await
        .unwrap();
    let (message, _) =
        InputOrigin::stable_identity(channel, Some("routine-runtime"), provenance.get("metadata"))
            .unwrap();
    assert_eq!(replayed.message_id, message);
    let joined = crate::services::turn_orchestrator::joined_intervention(
        replayed.clone(),
        &[],
        (std::time::SystemTime::now(), std::time::Instant::now()),
    );
    assert_eq!(joined.text, prompt);
    assert!(
        original(
            &mailbox,
            (&turn_id, channel, prompt.trim()),
            &mut provenance
        )
        .await
        .is_err()
    );
    let saved = mailbox.v2_admission_context(replayed, ticket.as_str().into());
    let saved = saved.await.unwrap().unwrap();
    assert_eq!(saved["request_owner_name"], "routine-runtime");
    assert_eq!(saved["channel_name_hint"], "adk-cc");
    assert_eq!(saved["preserve_prompt_whitespace"], true);
    assert_eq!(saved["metadata"]["human_input"]["origin_id"], origin_id);
    assert!(synthetic_original("discord:1:x", channel, "headless", 1).is_err());
}

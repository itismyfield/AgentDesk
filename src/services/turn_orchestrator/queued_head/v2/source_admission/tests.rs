use super::*;
use crate::config::TestRuntimeRootGuard;
use crate::services::discord::runtime_store::durable_probe::{Plan, Step, Watch};
use crate::services::turn_orchestrator::ChannelMailboxRegistry;
use crate::services::turn_orchestrator::queued_head::v2::routine_settlement::Disposition;
use crate::services::turn_orchestrator::queued_head::v2_types::PreparedPayload;
use poise::serenity_prelude::ChannelId;
use serde_json::json;

pub(crate) fn original(id: u64, text: &str) -> PendingQueueItem {
    serde_json::from_value(json!({"author_id":7,"message_id":id,"channel_id":7272,
        "source_message_ids":[id],"queued_generation":5,"text":text}))
    .unwrap()
}

pub(crate) fn fixture_path(channel: u64) -> std::path::PathBuf {
    crate::services::turn_orchestrator::pending_queue_persistence::pending_queue_file_path(
        &crate::services::provider::ProviderKind::Claude,
        "s3b",
        ChannelId::new(channel),
    )
    .unwrap()
}

fn owner() -> Owner {
    Owner::adopt(fixture_path(727370), "s3b".into()).unwrap()
}

#[test]
fn queue_notice_claim_preserves_front_grants_and_ticket_identity() {
    let _root = TestRuntimeRootGuard::new();
    let mut owner = owner();
    let mut original = original(7_930_001, "queued body");
    original.queue_notice_claimed = Some(false);
    let ticket = Ticket::new("notice-grant").unwrap();
    Custody::with_ticket(&original, ticket.clone())
        .advance(&mut owner)
        .unwrap();
    assert_eq!(owner.snapshot.items[0].queue_notice_claimed, Some(false));
    let unclaimed = std::fs::read_to_string(&owner.path).unwrap();
    assert!(!unclaimed.contains("queue_notice_claimed"));
    let front = owner.front().unwrap();
    owner.grant_front(&front).unwrap();
    assert!(owner.claim_queue_notice(&ticket.0, &original).unwrap());
    let claimed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&owner.path).unwrap()).unwrap();
    assert_eq!(claimed["items"][0]["queue_notice_claimed"], true);
    assert!(owner.claim_turn(original.message_id, &front).is_some());
    assert_eq!(owner.exact_turn(&ticket, &original), Ok(TurnBind::NotArmed));
    let mut edited = original.clone();
    edited.text.push_str(" changed");
    assert!(owner.exact_turn(&ticket, &edited).is_err());
    let mut restored = Owner::adopt(owner.path.clone(), "s3b".into()).unwrap();
    assert_eq!(restored.snapshot.items[0].queue_notice_claimed, Some(true));
    assert_eq!(
        restored.exact_turn(&ticket, &original),
        Ok(TurnBind::NotArmed)
    );
    assert!(!restored.claim_queue_notice(&ticket.0, &original).unwrap());
}

#[tokio::test]
async fn two_mailbox_requests_share_custody_and_ack_once() {
    let _root = TestRuntimeRootGuard::new();
    let registry = ChannelMailboxRegistry::default();
    let handle = registry.handle(ChannelId::new(727_371));
    handle
        .v2_adopt(fixture_path(727371), "two".into())
        .await
        .unwrap();
    let custody = Arc::new(Mutex::new(Custody::new(&original(
        8_000_000_000_000_001_100,
        "same input",
    ))));
    let (a, b) = tokio::join!(handle.v2_admit(custody.clone()), handle.v2_admit(custody));
    let results = [a.unwrap(), b.unwrap()];
    assert_eq!(
        results.iter().filter(|r| **r == Admitted::Queued).count(),
        1
    );
    assert_eq!(
        results
            .iter()
            .filter(|r| **r == Admitted::Duplicate)
            .count(),
        1
    );
    assert_eq!(
        handle
            .v2_request(|s| Ok(s.as_ref().unwrap().snapshot.items.len()))
            .await
            .unwrap(),
        1
    );
}

#[test]
fn s3d_regression_admission_receipt_survives_later_owner_commits() {
    let _root = TestRuntimeRootGuard::new();
    let mut owner = owner();
    let mut custody = Custody::new(&original(8_000_000_000_000_001_310, "synthetic original"));
    let watch = Watch::new(
        &owner.path,
        Plan {
            fail: vec![Step::ParentSync],
            ..Default::default()
        },
    );
    assert_eq!(custody.advance(&mut owner), Err(AdmitError::Pending));
    drop(watch);
    owner.recover().unwrap();
    owner
        .enqueue_fixture(&original(8_000_000_000_000_001_311, "later original"))
        .unwrap();
    assert_eq!(
        custody.advance(&mut owner),
        Ok(Admitted::Queued),
        "committed admission must survive later snapshot changes"
    );
    assert_eq!(
        owner.snapshot.items.len(),
        2,
        "pending custody cannot reenqueue its synthetic original"
    );
    assert_eq!(custody.advance(&mut owner), Ok(Admitted::Duplicate));
}

fn seed_oversized_receipt_cache(owner: &mut Owner) -> Vec<String> {
    // Recreate a file and its loaded snapshot from a writer without the save-time cap.
    let first = owner.snapshot.admission_sequence + 1;
    owner.snapshot.admission_receipts.extend(
        (first..first + 260).map(|seq| format!("{seq}:{}", uuid::Uuid::from_u128(seq.into()))),
    );
    owner.snapshot.admission_sequence += 260;
    let bytes = serde_json::to_string_pretty(&owner.snapshot).unwrap();
    std::fs::write(&owner.path, &bytes).unwrap();
    owner.bytes = Some(bytes);
    owner.snapshot.admission_receipts.clone()
}

fn assert_saved_receipt_cap(path: &std::path::Path, receipts: &[String]) {
    let saved: SnapshotV2 = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(saved.admission_receipts.len(), 256);
    assert_eq!(saved.admission_receipts, receipts[receipts.len() - 256..]);
}

#[test]
fn receipt_cap_on_admission_keeps_the_pending_ticket() {
    let _root = TestRuntimeRootGuard::new();
    let mut owner = owner();
    let mut receipts = seed_oversized_receipt_cache(&mut owner);
    let input = original(8_000_000_000_000_001_320, "admission after overflow");
    let ticket = Ticket::new("pending-after-overflow").unwrap();
    receipts.push(ticket.receipt(&input));
    let watch = Watch::new(
        &owner.path,
        Plan {
            fail: vec![Step::ParentSync],
            ..Default::default()
        },
    );
    let mut custody = Custody::with_ticket(&input, ticket);
    assert_eq!(custody.advance(&mut owner), Err(AdmitError::Pending));
    assert_saved_receipt_cap(&owner.path, &receipts);
    drop(watch);
    assert_eq!(custody.advance(&mut owner), Ok(Admitted::Queued));
    assert_eq!(custody.advance(&mut owner), Ok(Admitted::Duplicate));
}

#[test]
fn receipt_cap_on_resave_compacts_a_loaded_queue() {
    let _root = TestRuntimeRootGuard::new();
    let mut owner = owner();
    let receipts = seed_oversized_receipt_cache(&mut owner);
    let logs = tempfile::tempdir().unwrap();
    let audit = logs.path().join("receipt-cap.log");
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(std::fs::File::create(&audit).unwrap())
        .finish();
    crate::logging::test_capture::pin_callsite_interest();

    tracing::subscriber::with_default(subscriber, || {
        owner.tick(1).unwrap();
        owner.tick(2).unwrap();
    });

    assert_saved_receipt_cap(&owner.path, &receipts);
    let log = std::fs::read_to_string(audit).unwrap();
    let removed = &receipts[..receipts.len() - 256];
    assert_eq!(log.matches(&format!("receipts={removed:?}")).count(), 1);
}

#[test]
fn receipt_cap_on_restore_keeps_an_older_queued_ticket() {
    let _root = TestRuntimeRootGuard::new();
    let mut owner = owner();
    let item = original(8_000_000_000_000_001_321, "restored original");
    let ticket = Ticket::new("restored-ticket").unwrap();
    assert_eq!(
        Custody::with_ticket(&item, ticket.clone()).advance(&mut owner),
        Ok(Admitted::Queued)
    );
    let receipts = seed_oversized_receipt_cache(&mut owner);
    let path = owner.path.clone();
    drop(owner);

    let mut restored = Owner::adopt(path, "s3b".into()).unwrap();

    let saved: SnapshotV2 =
        serde_json::from_slice(&std::fs::read(&restored.path).unwrap()).unwrap();
    let expected = receipts[..1]
        .iter()
        .chain(&receipts[receipts.len() - 255..]);
    assert!(saved.admission_receipts.iter().eq(expected));
    assert_eq!(restored.exact_turn(&ticket, &item), Ok(TurnBind::NotArmed));
    assert_eq!(
        Custody::with_ticket(&item, ticket).advance(&mut restored),
        Ok(Admitted::Duplicate)
    );
}

#[test]
fn receipt_cap_on_merging_a_retained_copy_keeps_its_ticket() {
    let _root = TestRuntimeRootGuard::new();
    let mut owner = owner();
    let item = original(
        8_000_000_000_000_001_322,
        "retained original and queued copy",
    );
    let ticket = Ticket::new("retained-ticket").unwrap();
    assert_eq!(
        Custody::with_ticket(&item, ticket.clone()).advance(&mut owner),
        Ok(Admitted::Queued)
    );
    let attempt = serde_json::from_value(json!({"nonce":"retained","provider":"claude",
        "target":{"host":"tmux","owner":"pane","root":"/test","execution_nonce":"e"},
        "source":{"kind":"pre_source"}}))
    .unwrap();
    owner
        .reserve_unit(attempt, |item| Some(("user".into(), item.text.clone())))
        .unwrap();
    let input = owner.snapshot.head_injection.take().unwrap();
    owner.snapshot.retained_inputs.push(RetainedInput {
        input,
        reason: RetainedReason::Rejected {
            reason: "known_not_sent: vetoed: NotBusy".into(),
            start_failure: None,
        },
        disposition: Some(RetainedDisposition::KnownNotSent),
        notice: NoticeIntent {
            kind: "retained_retry_required".into(),
            enqueued: false,
        },
    });
    owner.snapshot.admission_receipts.clear();
    let receipts = seed_oversized_receipt_cache(&mut owner);

    assert_eq!(owner.recover_retained_inputs(false).unwrap().len(), 1);

    assert_saved_receipt_cap(&owner.path, &receipts);
    assert_eq!(owner.snapshot.items.len(), 1);
    assert_eq!(owner.exact_turn(&ticket, &item), Ok(TurnBind::NotArmed));
}

type Handle = crate::services::turn_orchestrator::ChannelMailboxHandle;

/// An actor that adopted `channel`'s fixture file; the registry keeps it alive.
async fn ticket_owner(channel: u64, namespace: &str) -> (ChannelMailboxRegistry, Handle) {
    let registry = ChannelMailboxRegistry::default();
    let handle = registry.handle(ChannelId::new(channel));
    handle
        .v2_adopt(fixture_path(channel), namespace.into())
        .await
        .unwrap();
    (registry, handle)
}

#[tokio::test]
async fn receipt_cap_preserves_queued_and_unconfirmed_inputs_across_adoption() {
    let _root = TestRuntimeRootGuard::new();
    let channel = 727_383;
    let namespace = "active-receipts";
    let (_registry, handle) = ticket_owner(channel, namespace).await;
    let retained = original(8_000_000_000_000_001_329, "unconfirmed input");
    let queued = original(8_000_000_000_000_001_330, "queued input");
    let path = fixture_path(channel);
    for (input, ticket) in [(&retained, "retained"), (&queued, "queued")] {
        assert_eq!(
            handle.v2_admit_ticket(input.clone(), ticket.into()).await,
            Ok(Admitted::Queued)
        );
    }
    let key = handle
        .v2_request(|slot| {
            let owner = slot.as_mut().unwrap();
            let attempt = serde_json::from_value(json!({"nonce":"unconfirmed","provider":"claude",
                "target":{"host":"tmux","owner":"cap-pane","root":"/test","execution_nonce":"e"},
                "source":{"kind":"pre_source"}}))
            .unwrap();
            let payload = PreparedPayload {
                frame: "frame".into(),
                digest: "digest".into(),
                attribution: json!({}),
                followers: Vec::new(),
            };
            let key = owner.reserve(attempt, payload)?;
            drop(owner.arm(&key, 0)?);
            owner.tick(30_000)?;
            Ok(key)
        })
        .await
        .unwrap();
    let mut withdrawn_receipts = Vec::new();
    for n in 0..256 {
        let withdrawn = original(8_000_000_000_000_002_000 + n, "withdrawn before admission");
        let ticket = format!("withdrawn-{n}");
        withdrawn_receipts.push(Ticket::new(&ticket).unwrap().receipt(&withdrawn));
        assert_eq!(
            handle
                .settle_routine_input(
                    (namespace.into(), ticket),
                    withdrawn,
                    json!({"origin":"routine"}),
                    false,
                )
                .await
                .unwrap(),
            Disposition::Withdrawn
        );
    }
    drop(handle);
    drop(_registry);

    let mut restored = Owner::adopt(path, namespace.into()).unwrap();
    assert_eq!(restored.snapshot.admission_receipts.len(), 256);
    assert_eq!(
        withdrawn_receipts
            .iter()
            .filter(|receipt| !restored.snapshot.admission_receipts.contains(receipt))
            .count(),
        2,
        "overflow must remove only withdrawn inputs' receipts"
    );
    for (input, raw) in [(&retained, "retained"), (&queued, "queued")] {
        let ticket = Ticket::new(raw).unwrap();
        assert!(
            restored
                .snapshot
                .admission_receipts
                .contains(&ticket.receipt(input)),
            "{raw}"
        );
        assert_eq!(
            Custody::with_ticket(input, ticket).advance(&mut restored),
            Ok(Admitted::Duplicate)
        );
    }
    assert_eq!(restored.snapshot.items.len(), 1);
    assert!(same_original(&restored.snapshot.items[0], &queued));
    assert_eq!(restored.snapshot.retained_inputs.len(), 1);
    assert!(same_original(
        &restored.snapshot.retained_inputs[0].input.original,
        &retained
    ));
    restored.settle(&key, true, 30_001).unwrap();
    assert!(restored.snapshot.retained_inputs.is_empty());
    assert_eq!(restored.snapshot.items.len(), 1);
}

#[tokio::test]
async fn receipt_cap_keeps_a_partitioned_ticket_from_an_older_snapshot() {
    let _root = TestRuntimeRootGuard::new();
    let channel = 727_384;
    let namespace = "partitioned-receipts";
    let path = fixture_path(channel);
    let (registry, handle) = ticket_owner(channel, namespace).await;
    let (a, b) = (7_968_100, 7_968_200);
    let known = original(a, "known A");
    assert_eq!(
        handle.v2_admit_ticket(known, "known-a".into()).await,
        Ok(Admitted::Queued)
    );
    let mut whole = original(a, "known A\nfresh B");
    whole.source_message_ids = vec![a, b];
    whole.source_text_segments = serde_json::from_value(json!([
        {"message_id":a,"text":"known A"},{"message_id":b,"text":"fresh B"}
    ]))
    .unwrap();
    let ticket = "partitioned-ab";
    assert_eq!(
        handle.v2_admit_ticket(whole.clone(), ticket.into()).await,
        Ok(Admitted::Queued)
    );
    let withdraw = |n: u64| {
        (
            format!("old-withdrawal-{n}"),
            original(7_980_000 + n, "withdrawal"),
        )
    };
    for n in 0..254 {
        let (ticket, item) = withdraw(n);
        assert_eq!(
            handle
                .settle_routine_input(
                    (namespace.into(), ticket),
                    item,
                    json!({"origin":"routine"}),
                    false
                )
                .await
                .unwrap(),
            Disposition::Withdrawn
        );
    }
    drop(handle);
    drop(registry);

    // Serialize the already admitted inputs with the older snapshot's field set.
    let mut old: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    old.as_object_mut()
        .unwrap()
        .remove("unbound_admission_members")
        .unwrap();
    std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
    let (_registry, restored) = ticket_owner(channel, namespace).await;
    assert_eq!(
        restored.v2_admission_status(ticket.into()).await,
        Ok(TicketStatus::Committed)
    );
    let (withdrawal, item) = withdraw(254);
    assert_eq!(
        restored
            .settle_routine_input(
                (namespace.into(), withdrawal),
                item,
                json!({"origin":"routine"}),
                false
            )
            .await
            .unwrap(),
        Disposition::Withdrawn
    );
    assert_eq!(
        restored.v2_admission_status(ticket.into()).await,
        Ok(TicketStatus::Committed)
    );
    assert_eq!(
        restored.v2_admit_ticket(whole, ticket.into()).await,
        Ok(Admitted::Duplicate)
    );
    let (texts, receipts) = held(&restored).await;
    assert_eq!(texts, ["known A", "fresh B"]);
    assert_eq!(receipts.len(), 256);
}

#[tokio::test]
async fn receipt_cap_on_withdrawal_keeps_the_seal() {
    let _root = TestRuntimeRootGuard::new();
    let channel = 727_382;
    let (_registry, handle) = ticket_owner(channel, "withdrawal").await;
    let mut receipts = handle
        .v2_request(|slot| Ok(seed_oversized_receipt_cache(slot.as_mut().unwrap())))
        .await
        .unwrap();
    let input = original(8_000_000_000_000_001_323, "withdrawn routine");
    let ticket = "withdrawn-ticket";
    let context = json!({"origin":"headless"});
    receipts.push(Ticket::new(ticket).unwrap().receipt(&input));

    handle
        .settle_routine_input(
            ("withdrawal".into(), ticket.into()),
            input.clone(),
            context.clone(),
            false,
        )
        .await
        .unwrap();
    assert_saved_receipt_cap(&fixture_path(channel), &receipts);

    handle
        .v2_request(|slot| {
            let owner = slot.as_mut().unwrap();
            seed_oversized_receipt_cache(owner);
            owner.tick(1)
        })
        .await
        .unwrap();
    assert!(matches!(
        handle
            .v2_admit_ticket_with_context(input, ticket.into(), context)
            .await,
        Err(AdmitError::Conflict(_))
    ));
}

/// The owner's queued texts and admission receipts.
async fn held(handle: &Handle) -> (Vec<String>, Vec<String>) {
    handle
        .v2_request(|slot| {
            let owner = slot.as_ref().ok_or("no owner")?;
            let texts = owner
                .snapshot
                .items
                .iter()
                .map(|i| i.text.clone())
                .collect();
            Ok((texts, owner.snapshot.admission_receipts.clone()))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn stable_ticket_readmission_is_duplicate() {
    let _root = TestRuntimeRootGuard::new();
    let (_registry, handle) = ticket_owner(727_381, "tickets").await;
    let input = original(8_000_000_000_000_001_810, "routine prompt");
    let ticket = || "run-7272-a".to_string();
    assert_eq!(
        handle.v2_admit_ticket(input.clone(), ticket()).await,
        Ok(Admitted::Queued)
    );
    assert_eq!(
        handle.v2_admit_ticket(input, ticket()).await,
        Ok(Admitted::Duplicate),
        "the same ticket is acknowledged once"
    );
    let (texts, receipts) = held(&handle).await;
    assert_eq!(texts, ["routine prompt"]);
    assert_eq!(receipts.len(), 1);
    assert!(receipts[0].starts_with("tk:run-7272-a:"), "{receipts:?}");
    assert_eq!(
        handle.v2_admission_status(ticket()).await,
        Ok(TicketStatus::Committed)
    );
}

#[tokio::test]
async fn delivered_routines_never_block_an_ordinary_admission_or_its_pending_retry() {
    const NAMESPACE: &str = "routines";
    const RECEIPT_CAP: usize = 256;
    let _root = TestRuntimeRootGuard::new();
    let channel = 727_383;
    let path = fixture_path(channel);
    let (_registry, handle) = ticket_owner(channel, NAMESPACE).await;
    let (a, b) = (7_969_100, 7_969_200);
    let known = original(a, "known A");
    let first = known.clone();
    handle
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            for n in 0..RECEIPT_CAP as u64 {
                let input = if n == 0 {
                    first.clone()
                } else {
                    original(7_970_000 + n, &format!("filler {n}"))
                };
                let ticket = Ticket::new(&format!("run-{n}"))?;
                owner
                    .admit_with_context(&input, ticket, json!({"run_id":n,"origin":"routine"}))
                    .map_err(|e| format!("{e:?}"))?;
                let attempt = serde_json::from_value(json!({"nonce":format!("filler-{n}"),"provider":"claude",
                    "target":{"host":"tmux","owner":"cap-pane","root":"/test","execution_nonce":"e"},
                    "source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,"binding_watermark":null}}))
                .map_err(|e| e.to_string())?;
                let payload = PreparedPayload {
                    frame: "frame".into(),
                    digest: "digest".into(),
                    attribution: json!({}),
                    followers: Vec::new(),
                };
                let key = owner.reserve(attempt, payload)?;
                drop(owner.arm(&key, 0)?);
                owner.settle(&key, true, 1)?;
            }
            Ok(())
        })
        .await
        .unwrap();

    let mut whole = original(a, "known A\nfresh B");
    whole.source_message_ids = vec![a, b];
    whole.source_text_segments = serde_json::from_value(json!([
        {"message_id":a,"text":"known A"},{"message_id":b,"text":"fresh B"}]))
    .unwrap();
    let watch = Watch::new(
        &path,
        Plan {
            fail: vec![Step::ParentSync],
            ..Default::default()
        },
    );
    assert_eq!(
        handle.v2_admit_ticket(whole.clone(), "run-ab".into()).await,
        Err(AdmitError::Pending)
    );
    drop(watch);
    assert_eq!(
        handle.v2_admit_ticket(whole, "run-ab".into()).await,
        Ok(Admitted::Queued),
        "the retry resolves the same receipt"
    );
    let (texts, held) = held(&handle).await;
    assert_eq!(texts, ["fresh B"]);
    assert_eq!(held.len(), RECEIPT_CAP);
    assert!(held[0].starts_with("tk:run-1:"), "{:?}", &held[..2]);
    assert!(held.last().unwrap().starts_with("tk:run-ab:"), "{held:?}");
    let restored = Owner::adopt(path, NAMESPACE.into()).unwrap();
    assert_eq!(restored.snapshot.admission_receipts, held);
    let disposition = handle
        .settle_routine_input(
            (NAMESPACE.into(), "run-0".into()),
            known,
            json!({"run_id":0,"origin":"routine"}),
            true,
        )
        .await
        .unwrap();
    assert_eq!(disposition, Disposition::Submitted);
}

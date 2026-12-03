//! #8519: the admission receipt cap through the routine admission and settlement paths.
use super::*;
use crate::services::turn_orchestrator::queued_head::v2::routine_settlement::Disposition;

const NAMESPACE: &str = "routines";

/// Admits `count` unticketed inputs one at a time and delivers each, as the queue serves them.
async fn admit_and_deliver(handle: &Handle, count: u64) {
    handle
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            for n in 0..count {
                let input = original(7_970_000 + n, &format!("filler {n}"));
                Custody::new(&input)
                    .advance(owner)
                    .map_err(|e| format!("{e:?}"))?;
                deliver(owner, &format!("filler-{n}"))?;
            }
            Ok(())
        })
        .await
        .unwrap();
}

/// Reserves, arms, and settles the front input as delivered.
fn deliver(owner: &mut Owner, nonce: &str) -> Result<(), String> {
    let attempt = serde_json::from_value(json!({"nonce":nonce,"provider":"claude",
        "target":{"host":"tmux","owner":"cap-pane","root":"/test","execution_nonce":"e"},
        "source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,"binding_watermark":null}}))
    .map_err(|e| e.to_string())?;
    let payload = crate::services::turn_orchestrator::queued_head::v2_types::PreparedPayload {
        frame: "frame".into(),
        digest: "digest".into(),
        attribution: json!({}),
        followers: Vec::new(),
    };
    let key = owner.reserve(attempt, payload)?;
    drop(owner.arm(&key, 0)?);
    owner.settle(&key, true, 1)
}

async fn receipts(handle: &Handle) -> Vec<String> {
    held(handle).await.1
}

async fn settle(
    handle: &Handle,
    input: &PendingQueueItem,
    context: &serde_json::Value,
) -> Disposition {
    handle
        .settle_routine_input(
            (NAMESPACE.into(), "run-a".into()),
            input.clone(),
            context.clone(),
            true,
        )
        .await
        .unwrap()
}

/// #8519 regression: a routine delivered before 256 later inputs still settles as submitted while
/// its settled bind lives, because the cap keeps the receipt that bind reads.
#[tokio::test]
async fn a_delivered_routine_settles_submitted_after_the_receipt_cap() {
    let _root = TestRuntimeRootGuard::new();
    let (_registry, handle) = ticket_owner(727_381, NAMESPACE).await;
    let routine = original(7_969_001, "routine body");
    let context = json!({"run_id":"a","origin":"routine"});
    let admitted = handle
        .v2_admit_ticket_with_context(routine.clone(), "run-a".into(), context.clone())
        .await;
    assert_eq!(admitted, Ok(Admitted::Queued));
    handle
        .v2_request(|slot| deliver(slot.as_mut().ok_or("no owner")?, "routine-a"))
        .await
        .unwrap();
    admit_and_deliver(&handle, RECEIPT_CAP as u64).await;
    let held = receipts(&handle).await;
    assert_eq!(held.len(), RECEIPT_CAP);
    assert!(held[0].starts_with("tk:"), "{:?}", &held[..2]);
    assert_eq!(
        settle(&handle, &routine, &context).await,
        Disposition::Submitted
    );
}

/// #8519 regression: a routine withdrawn before its first key keeps its sealed receipt, counted
/// inside the cap, and the same ticket cannot admit again.
#[tokio::test]
async fn a_withdrawn_routine_counts_inside_the_receipt_cap_and_stays_sealed() {
    let _root = TestRuntimeRootGuard::new();
    let (_registry, handle) = ticket_owner(727_382, NAMESPACE).await;
    let routine = original(7_969_002, "routine body");
    let context = json!({"run_id":"a","origin":"routine"});
    let admitted = handle
        .v2_admit_ticket_with_context(routine.clone(), "run-a".into(), context.clone())
        .await;
    assert_eq!(admitted, Ok(Admitted::Queued));
    assert_eq!(
        settle(&handle, &routine, &context).await,
        Disposition::Withdrawn
    );
    admit_and_deliver(&handle, RECEIPT_CAP as u64).await;
    let held = receipts(&handle).await;
    assert_eq!(held.len(), RECEIPT_CAP);
    assert!(held[0].starts_with("tk:"), "{:?}", &held[..2]);
    assert!(matches!(
        handle
            .v2_admit_ticket_with_context(routine.clone(), "run-a".into(), context.clone())
            .await,
        Err(AdmitError::Conflict(_))
    ));
    assert_eq!(
        settle(&handle, &routine, &context).await,
        Disposition::Withdrawn
    );
}

//! #8519: the admission receipt cap through the routine admission and settlement paths.
use super::*;
use crate::services::turn_orchestrator::queued_head::v2::routine_settlement::Disposition;

const NAMESPACE: &str = "routines";

type Admit = fn(&mut Owner, u64) -> Result<(), String>;

/// Admits `count` inputs one at a time the way `admit` names and delivers each, as the queue
/// serves them.
async fn admit_and_deliver(handle: &Handle, count: u64, admit: Admit) {
    handle
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            for n in 0..count {
                admit(owner, n)?;
                deliver(owner, &format!("filler-{n}"))?;
            }
            Ok(())
        })
        .await
        .unwrap();
}

fn filler(n: u64) -> PendingQueueItem {
    original(7_970_000 + n, &format!("filler {n}"))
}

/// An unticketed admission: its receipt has no bind.
fn plain(owner: &mut Owner, n: u64) -> Result<(), String> {
    Custody::new(&filler(n))
        .advance(owner)
        .map(drop)
        .map_err(|e| format!("{e:?}"))
}

/// A Discord-style ticketed admission: delivery leaves a settled bind on its receipt.
fn ticketed(owner: &mut Owner, n: u64) -> Result<(), String> {
    Custody::with_ticket(&filler(n), Ticket::new(&format!("filler-{n}"))?)
        .advance(owner)
        .map(drop)
        .map_err(|e| format!("{e:?}"))
}

/// A routine admission with its execution context; filler 0 is the known message A.
fn routine(owner: &mut Owner, n: u64) -> Result<(), String> {
    let input = if n == 0 { known_a() } else { filler(n) };
    let ticket = Ticket::new(&format!("run-{n}"))?;
    owner
        .admit_with_context(&input, ticket, json!({"run_id":n,"origin":"routine"}))
        .map(drop)
        .map_err(|e| format!("{e:?}"))
}

const A: u64 = 7_969_100;
const B: u64 = 7_969_200;

fn known_a() -> PendingQueueItem {
    original(A, "known A")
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

/// #8519 regression: a routine delivered before 257 ticketed inputs still settles as submitted
/// while its settled bind lives, and the cap still holds the queue at 256 receipts by dropping the
/// oldest ordinary ones, in an order that survives a reload.
#[tokio::test]
async fn a_delivered_routine_settles_submitted_while_settled_tickets_fill_the_cap() {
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
    // Ordinary tickets keep their settled binds for a day; 257 of them still leave 256 receipts.
    admit_and_deliver(&handle, RECEIPT_CAP as u64 + 1, ticketed).await;
    let held = receipts(&handle).await;
    assert_eq!(held.len(), RECEIPT_CAP);
    assert!(held[0].starts_with("tk:run-a:"), "{:?}", &held[..3]);
    assert!(
        held[1].starts_with("tk:filler-2:"),
        "the two oldest removable receipts left first: {:?}",
        &held[..3]
    );
    let restored = Owner::adopt(fixture_path(727_381), NAMESPACE.into()).unwrap();
    assert_eq!(restored.snapshot.admission_receipts, held);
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
    admit_and_deliver(&handle, RECEIPT_CAP as u64, plain).await;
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

/// #8519 regression: when every receipt is protected, an A+B admission that would queue only B
/// is refused as full before any write, so the queue never holds 257 receipts and an uncertain
/// publish cannot strand a dropped receipt; once the protecting binds expire the same ticket admits
/// and the oldest receipt makes room.
#[tokio::test]
async fn a_saturated_queue_refuses_admission_before_writing_and_admits_once_binds_expire() {
    let _root = TestRuntimeRootGuard::new();
    let channel = 727_383;
    let path = fixture_path(channel);
    let (_registry, handle) = ticket_owner(channel, NAMESPACE).await;
    admit_and_deliver(&handle, RECEIPT_CAP as u64, routine).await;
    let mut whole = original(A, "known A\nfresh B");
    whole.source_message_ids = vec![A, B];
    whole.source_text_segments = serde_json::from_value(json!([
        {"message_id":A,"text":"known A"},{"message_id":B,"text":"fresh B"}]))
    .unwrap();
    let before = std::fs::read(&path).unwrap();
    // A refused sync would turn any write into Pending; Full proves nothing was written.
    let watch = Watch::new(
        &path,
        Plan {
            fail: vec![Step::ParentSync],
            ..Default::default()
        },
    );
    assert_eq!(
        handle.v2_admit_ticket(whole.clone(), "run-ab".into()).await,
        Err(AdmitError::Full)
    );
    drop(watch);
    assert_eq!(
        handle.v2_admit_ticket(whole.clone(), "run-ab".into()).await,
        Err(AdmitError::Full),
        "the refusal holds while every receipt is protected"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(receipts(&handle).await.len(), RECEIPT_CAP);
    handle
        .v2_request(|slot| slot.as_mut().ok_or("no owner")?.tick(86_400_002))
        .await
        .unwrap();
    assert_eq!(
        handle.v2_admit_ticket(whole, "run-ab".into()).await,
        Ok(Admitted::Queued)
    );
    let (texts, held) = held(&handle).await;
    assert_eq!(texts.len(), 1);
    assert_eq!(held.len(), RECEIPT_CAP);
    assert!(held[0].starts_with("tk:run-1:"), "{:?}", &held[..2]);
    assert!(held.last().unwrap().starts_with("tk:run-ab:"), "{held:?}");
    let restored = Owner::adopt(path, NAMESPACE.into()).unwrap();
    assert_eq!(restored.snapshot.admission_receipts, held);
}

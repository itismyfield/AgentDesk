use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::time::Duration;

use chrono::Utc;
use sqlx::PgPool;

use super::repost_probe::{absent_evidence, run};
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::tui_o::repost::admission::{
    AdmittedKeys, Admitter, ApprovedRejected, BacklogReason, Candidate, OriginalGate, PriorBudget,
    classify, posted_receipts, report_backlog,
};
use crate::services::tui_o::repost::identity::{PieceKey, marker, piece_of};
use crate::services::tui_o::repost::io::probe::evidence::EvidenceScope;
use crate::services::tui_o::repost::io::probe::matcher::{
    Attribution, AttributionSnapshot, ObservedMessage, RecoveryKind, match_observations,
};
use crate::services::tui_o::repost::o_piece_attempts::{
    AttemptResult, GrantOutcome, GrantRequest, Intent, SlotGrant, attempts, grant, settle,
};
use crate::services::tui_o::repost::o_piece_delivery::{
    AdmitOutcome, Receipt, ReceiptMethod, ReceiptOutcome, load, record_receipt,
};
use crate::services::tui_o::repost::provenance::{ProvenanceEntry, ProvenanceLog};
use crate::services::tui_o::repost::send::RepostIds;
use crate::services::tui_o::shadow::{ShadowProvider, UnitKey, UnitKind};
#[cfg(unix)]
use crate::services::tui_o::store::ledger::{LedgerEntry, PieceDisposition};
use crate::services::tui_o::store::ledger::{PieceOutcome, PieceRecord};
#[cfg(unix)]
use crate::services::tui_o::store::{Initialized, OStore, STORE_DIR_NAME, StoreConfig};

pub(crate) const CHANNEL: u64 = 6325;
pub(crate) const BOT: u64 = 900;

fn unit(native_key: &str, kind: UnitKind) -> UnitKey {
    UnitKey {
        channel_id: CHANNEL,
        provider: ShadowProvider::Claude,
        native_key: native_key.into(),
        kind,
    }
}

fn record(native_key: &str, payload: &str, outcome: Option<PieceOutcome>) -> PieceRecord {
    PieceRecord {
        notice_origin: None,
        local_retry: None,
        outcome_at: None,
        unit_key: unit(native_key, UnitKind::Body),
        piece_index: 0,
        payload: payload.into(),
        anchor_id: 40,
        epoch: 1,
        prepared_at: Utc::now(),
        outcome,
    }
}

pub(crate) fn sidecar(dir: &tempfile::TempDir) -> ProvenanceLog {
    ProvenanceLog::open(&dir.path().join("repost-provenance.jsonl")).unwrap()
}

/// Activates at `frontier` and writes the intent each `(serial, record)` had at its POST.
fn sent_while_on(log: &mut ProvenanceLog, frontier: u64, sent: &[(u64, &PieceRecord)]) {
    let generation = log.activate(frontier).unwrap().generation;
    for (serial, record) in sent {
        let intent = ProvenanceEntry::intent(*serial, record, generation).unwrap();
        log.append(intent).unwrap();
    }
}

fn request(key: &PieceKey, revision: i64, intent: Intent) -> GrantRequest<'_> {
    GrantRequest {
        key,
        expected_revision: revision,
        intent,
        owner: "node-a",
        run_id: "run",
        ttl: Duration::from_secs(60),
    }
}

/// Consumes the next slot and settles it as an uncertain send; returns its slot.
pub(super) async fn send_uncertain(pool: &PgPool, key: &PieceKey, intent: Intent) -> u8 {
    let revision = load(pool, key).await.unwrap().unwrap().revision;
    let granted: SlotGrant = match grant(pool, request(key, revision, intent)).await.unwrap() {
        GrantOutcome::Granted(granted) => granted,
        other => panic!("grant: {other:?}"),
    };
    settle(pool, &granted, AttemptResult::Uncertain)
        .await
        .unwrap();
    granted.slot()
}

pub(super) async fn next_grant(pool: &PgPool, key: &PieceKey) -> GrantOutcome {
    let revision = load(pool, key).await.unwrap().unwrap().revision;
    grant(pool, request(key, revision, Intent::AutoReconfirm))
        .await
        .unwrap()
}

#[tokio::test]
async fn a_new_holder_never_resends_an_admitted_original_and_a_changed_payload_gets_no_budget_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let dir = tempfile::tempdir().unwrap();
    let mut log = sidecar(&dir);
    let sent = record("t10", "the piece", Some(PieceOutcome::NotFound));
    sent_while_on(&mut log, 3, &[(3, &sent)]);
    let holder_a = Admitter::new(&pool, "node-a", BOT);
    let Candidate::Eligible(original) = classify(3, &sent, log.state()) else {
        panic!("an on original");
    };
    holder_a.adopt_uncertain(&mut log, &original).await.unwrap();
    let key = original.key.clone();
    assert_eq!(send_uncertain(&pool, &key, Intent::AutoReconfirm).await, 1);

    // Holder B re-derives the piece under its own serial, as after a fork or a renumbered ledger.
    let holder_b = Admitter::new(&pool, "node-b", BOT);
    let index = holder_b.admitted_keys_for_test(CHANNEL).await;
    assert_eq!(
        index.original_for_test(&sent.unit_key, 0),
        OriginalGate::Admitted
    );
    assert_eq!(
        index.original_for_test(&sent.unit_key, 1),
        OriginalGate::SendLocal
    );
    let tool = unit("t10", UnitKind::Tool);
    assert_eq!(index.original_for_test(&tool, 0), OriginalGate::SendLocal);

    let dir_b = tempfile::tempdir().unwrap();
    let mut log_b = sidecar(&dir_b);
    let changed = record("t10", "the piece, edited", Some(PieceOutcome::NotFound));
    sent_while_on(&mut log_b, 17, &[(17, &changed)]);
    let Candidate::Eligible(rederived) = classify(17, &changed, log_b.state()) else {
        panic!("an on original of holder b");
    };
    let conflict = holder_b
        .adopt_uncertain(&mut log_b, &rederived)
        .await
        .unwrap();
    let AdmitOutcome::IdentityConflict(kept) = conflict else {
        panic!("a changed payload under an admitted key: {conflict:?}");
    };
    assert_eq!(
        (kept.payload.as_str(), kept.origin_serial),
        ("the piece", 3)
    );
    let slots: Vec<u8> = attempts(&pool, &key)
        .await
        .unwrap()
        .iter()
        .map(|a| a.slot)
        .collect();
    assert_eq!(slots, [0, 1]);
    assert_eq!(send_uncertain(&pool, &key, Intent::AutoReconfirm).await, 2);
    assert_eq!(next_grant(&pool, &key).await, GrantOutcome::CapReached);

    let down = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy(&db.database_url)
        .unwrap();
    down.close().await;
    let unread = Admitter::new(&down, "node-b", BOT);
    let index = unread.admitted_keys_for_test(CHANNEL).await;
    assert!(matches!(index, AdmittedKeys::Unreadable(_)));
    assert_eq!(
        index.original_for_test(&sent.unit_key, 0),
        OriginalGate::Unknown
    );
    pool.close().await;
    db.drop().await;
}

/// Admits each `(serial, native_key)` as an on original of `payload` that went uncertain.
pub(crate) async fn admit_on(
    pool: &PgPool,
    log: &mut ProvenanceLog,
    pieces: &[(u64, &str)],
    payload: &str,
) -> Vec<PieceKey> {
    let records: Vec<_> = pieces
        .iter()
        .map(|(serial, native_key)| {
            (
                *serial,
                record(native_key, payload, Some(PieceOutcome::NotFound)),
            )
        })
        .collect();
    let sent: Vec<_> = records
        .iter()
        .map(|(serial, record)| (*serial, record))
        .collect();
    sent_while_on(log, 3, &sent);
    let admitter = Admitter::new(pool, "node-a", BOT);
    let mut keys = Vec::new();
    for (serial, record) in &records {
        let Candidate::Eligible(original) = classify(*serial, record, log.state()) else {
            panic!("an on original");
        };
        admitter.adopt_uncertain(log, &original).await.unwrap();
        keys.push(original.key);
    }
    keys
}

async fn scope_now(pool: &PgPool, key: &PieceKey) -> EvidenceScope {
    let row = load(pool, key).await.unwrap().unwrap();
    let spent = attempts(pool, key).await.unwrap();
    EvidenceScope::of(&row, &spent, &run("run-1")).unwrap()
}

fn sent_by_bot(id: u64, content: &str) -> ObservedMessage {
    ObservedMessage {
        id,
        channel_id: CHANNEL,
        author_id: BOT,
        content: content.into(),
        rich_embeds: 0,
        footers: Vec::new(),
        nonce: None,
    }
}

fn attribute(
    scope: &EvidenceScope,
    snapshot: AttributionSnapshot,
    seen: &ObservedMessage,
) -> Attribution {
    let mut into = Attribution::default();
    match_observations(scope, &snapshot, [seen], &mut into);
    into
}

fn nobody_else() -> AttributionSnapshot {
    AttributionSnapshot::Known {
        receipts: BTreeMap::new(),
        same_payload: Vec::new(),
    }
}

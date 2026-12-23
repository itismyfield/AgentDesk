//! Obligation-ledger tests (#5071 T4-B2).
//!
//! Every case here uses an explicit path under a `TempDir`, so none of them
//! reads the process runtime root and none can write into a developer's real
//! `runtime/` tree.

use tempfile::TempDir;

use super::*;
use crate::services::discord::health::reachability::obligation::ObligationReason;

#[test]
fn retired_receipt_counter_is_absent_on_new_ledgers_and_preserved_on_rewrite() {
    let mut wire = serde_json::to_value(LedgerCounters::default()).unwrap();
    assert!(wire.get("retired_receipt_covered").is_none());
    for count in [0, 7] {
        wire["retired_receipt_covered"] = serde_json::json!(count);
        let restored: LedgerCounters = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(restored).unwrap(), wire);
    }
}

fn identity(dev: u64, ino: u64) -> TranscriptFileId {
    TranscriptFileId { dev, ino }
}

fn incarnation(session: &str, generation: i64, nonce: Option<&str>, ino: u64) -> LedgerIncarnation {
    LedgerIncarnation::new(
        session.to_string(),
        generation,
        nonce.map(str::to_string),
        identity(66, ino),
    )
}

fn obligation_record(start: u64, end: u64) -> CanonicalRecord {
    CanonicalRecord {
        generation_mtime_ns: 7,
        start,
        end,
        identity: identity(66, 900),
        reason: ObligationReason::AssistantText,
    }
}

/// Overwrite an existing ledger with `ledger` (fixture writer for other tests).
pub(in crate::services::discord) fn write_ledger_at(
    path: &Path,
    ledger: &ReachabilityLedger,
) -> Result<(), String> {
    transact_ledger_at(path, || {
        read_bootstrapped_ledger_at(path)?;
        Ok((Some(ledger.clone()), ()))
    })
}

fn append_ledger_at(
    path: &Path,
    records: Vec<CanonicalRecord>,
    observed_at_epoch_ms: u64,
) -> Result<Vec<ObligationExtinction>, String> {
    transact_ledger_at(path, || {
        let mut ledger = read_bootstrapped_ledger_at(path)?;
        let extinctions = ledger.append_obligations(records, observed_at_epoch_ms);
        Ok((Some(ledger), extinctions))
    })
}

fn retire_ledger_at(
    path: &Path,
    incarnation: LedgerIncarnation,
    bootstrap_offset: u64,
) -> Result<(), String> {
    transact_ledger_at(path, || {
        let ledger = read_bootstrapped_ledger_at(path)?;
        Ok((
            Some(ledger.retire_and_rebootstrap(incarnation, bootstrap_offset)),
            (),
        ))
    })
}

fn bootstrap_test_ledger(path: &Path) {
    bootstrap_ledger_at(path, incarnation("adk-chan", 42, None, 900), 0).expect("bootstrap ledger");
}

#[test]
fn a_ledger_from_another_schema_version_is_rejected_without_migration() {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("provider/9.json");
    bootstrap_test_ledger(&path);
    let bumped = std::fs::read_to_string(&path)
        .expect("read")
        .replace("\"schema_version\": 1", "\"schema_version\": 2");
    std::fs::write(&path, bumped).expect("rewrite");

    assert_eq!(
        read_ledger_at(&path),
        None,
        "the reader must reject an unknown schema rather than invent coverage"
    );
}

/// 4987 I13: an obligation leaves only through a NAMED reason. A superseded
/// incarnation retires its obligations onto `retired_incarnation` and the count
/// survives on the counter — the bytes are gone, the fact that they were never
/// subtracted is not.
#[test]
fn retiring_an_incarnation_counts_the_obligations_it_took_with_it() {
    let mut ledger = ReachabilityLedger::bootstrap(
        incarnation("adk-chan", 42, None, 900),
        0,
        LedgerCounters::default(),
    );
    ledger.append_obligations(
        vec![obligation_record(0, 10), obligation_record(10, 20)],
        1_700,
    );
    assert_eq!(ledger.counters.total_obligations, 2);

    let rebootstrapped =
        ledger.retire_and_rebootstrap(incarnation("adk-chan", 43, None, 901), 5_000);

    assert!(rebootstrapped.live_obligations().is_empty());
    assert_eq!(rebootstrapped.counters.retired_incarnation, 2);
    assert_eq!(
        rebootstrapped.counters.total_obligations, 2,
        "the 30-day record must survive a rotation"
    );
    assert_eq!(rebootstrapped.cursor_offset, 5_000);
    assert_eq!(rebootstrapped.bootstrap_offset, 5_000);
}

/// Concurrent writers open independent flock file descriptors. The lock must
/// cover each complete read-modify-write transaction so neither thread loses
/// records read from the other's prior commit.
#[test]
fn concurrent_append_ledger_at_calls_preserve_every_obligation() {
    const APPENDS_PER_THREAD: u64 = 128;

    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("provider/3003.json");
    bootstrap_test_ledger(&path);

    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let mut writers = Vec::new();
    for writer in 0..2_u64 {
        let path = path.clone();
        let barrier = std::sync::Arc::clone(&barrier);
        writers.push(std::thread::spawn(move || {
            barrier.wait();
            for index in 0..APPENDS_PER_THREAD {
                let start = (writer * APPENDS_PER_THREAD + index) * 10;
                append_ledger_at(
                    &path,
                    vec![obligation_record(start, start + 10)],
                    1_000 + index,
                )
                .expect("concurrent append");
            }
        }));
    }
    for writer in writers {
        writer.join().expect("writer thread");
    }

    let ledger = read_ledger_at(&path).expect("ledger present");
    assert_eq!(
        ledger.live_obligations().len(),
        2 * APPENDS_PER_THREAD as usize
    );
    assert_eq!(ledger.counters.total_obligations, 2 * APPENDS_PER_THREAD);
}

#[test]
fn mutation_transactions_reject_absent_and_unreadable_ledgers_without_replacing_them() {
    let dir = TempDir::new().expect("tempdir");
    let absent_path = dir.path().join("provider/absent.json");

    let absent_append_error = append_ledger_at(&absent_path, vec![obligation_record(0, 10)], 1_000)
        .expect_err("append must reject an absent ledger");
    let absent_retire_error =
        retire_ledger_at(&absent_path, incarnation("adk-chan", 43, None, 901), 10)
            .expect_err("retire must reject an absent ledger");
    println!("absent append error: {absent_append_error}");
    println!("absent retire error: {absent_retire_error}");
    assert_eq!(absent_append_error, "ledger not bootstrapped");
    assert_eq!(absent_retire_error, "ledger not bootstrapped");
    assert!(!ledger_file_exists(&absent_path));
    println!(
        "absent file exists after mutations: {}",
        ledger_file_exists(&absent_path)
    );

    let unreadable_path = dir.path().join("provider/unreadable.json");
    let original = "{ definitely not a reachability ledger";
    std::fs::write(&unreadable_path, original).expect("write malformed ledger");
    let unreadable_append_error =
        append_ledger_at(&unreadable_path, vec![obligation_record(0, 10)], 1_000)
            .expect_err("append must reject an unreadable ledger");
    let unreadable_retire_error =
        retire_ledger_at(&unreadable_path, incarnation("adk-chan", 43, None, 901), 10)
            .expect_err("retire must reject an unreadable ledger");
    println!("unreadable append error: {unreadable_append_error}");
    println!("unreadable retire error: {unreadable_retire_error}");
    assert_eq!(
        unreadable_append_error,
        "ledger unreadable or schema incompatible"
    );
    assert_eq!(
        unreadable_retire_error,
        "ledger unreadable or schema incompatible"
    );
    assert_eq!(
        std::fs::read_to_string(&unreadable_path).expect("malformed source remains readable"),
        original,
        "failed mutations must leave the original file untouched"
    );
    println!(
        "unreadable source preserved: {}",
        std::fs::read_to_string(&unreadable_path).expect("malformed source remains readable")
            == original
    );
}

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use chrono::Utc;
use sqlx::PgPool;
use tokio::time::Instant;

use super::admission_tests::{BOT, CHANNEL, admit_on, sidecar};
use super::repost_probe::{Fake, absent_evidence};
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::repost::admission::OriginalGate;
use crate::services::tui_o::repost::dispatch::{
    self, Admission, DispatchPermit, GuardReason, RepostWriter,
};
use crate::services::tui_o::repost::identity::{PieceKey, marker, payload_sha256, piece_of};
use crate::services::tui_o::repost::io::probe::evidence::{
    EvidenceScope, FIRST_PASS_AFTER, RunScope, SECOND_PASS_AFTER,
};
use crate::services::tui_o::repost::io::probe::matcher::{AttributionSnapshot, ObservedMessage};
use crate::services::tui_o::repost::io::probe::{ProbeRead, ProbeSession, Progress};
use crate::services::tui_o::repost::o_piece_attempts;
use crate::services::tui_o::repost::o_piece_delivery::{self, DeliveryRow};
use crate::services::tui_o::repost::provenance::{ProvenanceEntry, ProvenanceLog};
use crate::services::tui_o::repost::runner::{
    ChannelTurn, DispatchIntent, RepostHook, Runner, TurnWriter,
};
use crate::services::tui_o::repost::send::{
    AttemptGuard, BoundedTransport, CreatedMessage, DispatchReport, RepostEnvelope, RepostIds,
    WireOutcome, hand_over,
};
use crate::services::tui_o::shadow::{ShadowProvider, UnitKey, UnitKind};
use crate::services::tui_o::store::ledger::{LedgerEntry, LedgerState, PieceRecord};
use crate::services::tui_o::store::{ChannelStore, Initialized, OEra, OStore, StoreConfig};

#[path = "backlog_tests.rs"]
mod backlog_tests;

struct Writer {
    store: ChannelStore,
    gate: Arc<OwnershipGate>,
    live: Arc<AtomicBool>,
    source_allowed: Arc<AtomicBool>,
    prepared: usize,
}

impl Writer {
    fn new(dir: &tempfile::TempDir) -> Self {
        let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, dir.path())
            .unwrap()
            .unwrap();
        store
            .init_fixture_channel(&Initialized {
                policy_parent: None,
                channel: CHANNEL,
                sources: Vec::new(),
                initial_anchor: 40,
                build_digest: "d4act".into(),
                at: Utc::now(),
            })
            .unwrap();
        let era = OEra {
            switch_at: Utc::now(),
            initial_channels: vec![CHANNEL],
        };
        let store = store.open_channel(&era, CHANNEL).unwrap().unwrap();
        let gate = Arc::new(OwnershipGate::default());
        gate.acquired();
        Self {
            store,
            gate,
            live: Arc::new(AtomicBool::new(true)),
            source_allowed: Arc::new(AtomicBool::new(true)),
            prepared: 0,
        }
    }

    fn settled(&mut self, native: &str, payload: &str, outcome: LedgerEntry) {
        let serial = self.store.ledger().next_serial();
        self.store
            .append_ledger(LedgerEntry::Prepared {
                reply_to: None,
                notice_origin: None,
                local_retry: None,
                serial,
                unit_key: unit(native),
                piece_index: 0,
                payload: payload.into(),
                anchor_id: self.store.ledger().anchor(),
                epoch: 1,
            })
            .unwrap();
        self.store.append_ledger(outcome).unwrap();
    }
}

impl RepostWriter for Writer {
    type Lease = ();

    async fn settle_open(&mut self) -> bool {
        self.store.ledger().unresolved().is_none()
    }

    fn guard(&self) -> Result<(), String> {
        if self.live.load(Ordering::SeqCst) && self.source_allowed.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err("source or turn withdrawn".into())
        }
    }

    fn try_lease(&self) -> Option<Self::Lease> {
        Some(())
    }

    fn gate(&self) -> Arc<OwnershipGate> {
        Arc::clone(&self.gate)
    }

    fn live(&self) -> Arc<dyn Fn() -> bool + Send + Sync> {
        let (live, source) = (Arc::clone(&self.live), Arc::clone(&self.source_allowed));
        Arc::new(move || live.load(Ordering::SeqCst) && source.load(Ordering::SeqCst))
    }

    fn prepare(&mut self, _epoch: u64, _permit: &DispatchPermit) -> Result<(), String> {
        self.prepared += 1;
        Ok(())
    }

    async fn record(&mut self, _report: &DispatchReport) {}
}

impl TurnWriter for Writer {
    fn channel(&self) -> u64 {
        CHANNEL
    }

    fn ledger(&mut self) -> &LedgerState {
        self.store.ledger()
    }

    fn set_live(&self, live: bool) {
        self.live.store(live, Ordering::SeqCst);
    }
}

struct Io {
    reader: Fake,
    posts: Arc<AtomicUsize>,
}

impl Io {
    fn new() -> Self {
        let message = |id, payload: &str| ObservedMessage {
            id,
            channel_id: CHANNEL,
            author_id: BOT,
            content: payload.into(),
            rich_embeds: 0,
            footers: Vec::new(),
            nonce: None,
        };
        Self {
            reader: Fake::with([message(40, "anchor"), message(900, "permission proof")]),
            posts: Arc::default(),
        }
    }
}

impl ProbeRead for Io {
    fn credentials(&self) -> String {
        self.reader.credentials()
    }

    async fn message(&self, channel: u64, id: u64) -> Result<Option<ObservedMessage>, String> {
        self.reader.message(channel, id).await
    }

    async fn history(
        &self,
        channel: u64,
        before: Option<u64>,
        limit: u8,
    ) -> Result<Vec<ObservedMessage>, String> {
        self.reader.history(channel, before, limit).await
    }
}

impl BoundedTransport for Io {
    fn create(
        &self,
        envelope: &RepostEnvelope,
        guard: AttemptGuard,
    ) -> impl Future<Output = WireOutcome> + Send + 'static {
        let posts = Arc::clone(&self.posts);
        let body = serde_json::to_value(envelope.message()).unwrap();
        let footer = body["embeds"][0]["footer"]["text"]
            .as_str()
            .unwrap()
            .to_owned();
        async move {
            if let Err(reason) = guard.begin() {
                return WireOutcome::Unsent(reason);
            }
            posts.fetch_add(1, Ordering::SeqCst);
            WireOutcome::Created(CreatedMessage {
                id: 7_000,
                author_id: BOT,
                content: String::new(),
                footers: vec![footer],
            })
        }
    }
}

fn unit(native: &str) -> UnitKey {
    UnitKey {
        channel_id: CHANNEL,
        provider: ShadowProvider::Claude,
        native_key: native.into(),
        kind: UnitKind::Body,
    }
}

fn run() -> RunScope {
    RunScope {
        holder: "d4act".into(),
        run: "activation".into(),
        credentials: "creds".into(),
        evidence_generation: 1,
    }
}

async fn ready_probe(pool: &PgPool, key: &PieceKey, io: &Io) -> (EvidenceScope, ProbeSession) {
    let row = o_piece_delivery::load(pool, key).await.unwrap().unwrap();
    let attempts = o_piece_attempts::attempts(pool, key).await.unwrap();
    let scope = EvidenceScope::of(&row, &attempts, &run()).unwrap();
    let mut probe = ProbeSession::new(scope.clone(), vec![900], Instant::now() - FIRST_PASS_AFTER);
    let known = AttributionSnapshot::Known {
        receipts: BTreeMap::new(),
        same_payload: Vec::new(),
    };
    assert!(matches!(
        probe.advance(io, &run(), &known).await,
        Progress::FirstPassDone { .. }
    ));
    // Advance only the probe clock, then resume before any PostgreSQL future is polled.
    tokio::time::pause();
    tokio::time::advance(SECOND_PASS_AFTER).await;
    tokio::time::resume();
    (scope, probe)
}

#[derive(Clone, Copy)]
enum Failure {
    Open,
    Activation,
    Admission,
    Resume,
    Missing,
    IdentityConflict,
}

async fn admission_failure_case(failure: Failure, broken: bool) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let dir = tempfile::tempdir().unwrap();
    let mut writer = Writer::new(&dir);
    writer.settled(
        "candidate",
        "candidate payload",
        LedgerEntry::NotFound { serial: 0 },
    );
    writer.settled(
        "proof",
        "permission proof",
        LedgerEntry::Posted {
            serial: 1,
            msg_id: 900,
            confirmation: None,
        },
    );
    let record = writer.store.ledger().piece(0).unwrap().clone();
    let candidate = piece_of(&record).unwrap();
    let ready =
        admit_on(&pool, &mut sidecar(&dir), &[(3, "ready")], "ready payload").await[0].clone();
    let path = dir.path().join("turn-provenance.jsonl");
    let mut log = ProvenanceLog::open(&path).unwrap();
    let generation = log.activate(0).unwrap().generation;
    log.append(ProvenanceEntry::intent(0, &record, generation).unwrap())
        .unwrap();
    if matches!(failure, Failure::Resume | Failure::Missing) {
        let serial = if broken && matches!(failure, Failure::Missing) {
            100
        } else {
            0
        };
        log.append(ProvenanceEntry::AdmissionPending { serial })
            .unwrap();
    }
    if broken && matches!(failure, Failure::IdentityConflict) {
        admit_on(
            &pool,
            &mut sidecar(&dir),
            &[(4, "candidate")],
            "conflicting payload",
        )
        .await;
    }
    if broken && matches!(failure, Failure::Admission | Failure::Resume) {
        sqlx::raw_sql(
            "CREATE FUNCTION fail_candidate() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN IF NEW.native_key = 'candidate' THEN RAISE EXCEPTION 'candidate only'; END IF;
             RETURN NEW; END $$;
             CREATE TRIGGER fail_candidate BEFORE INSERT ON o_piece_delivery
             FOR EACH ROW EXECUTE FUNCTION fail_candidate()",
        )
        .execute(&pool)
        .await
        .unwrap();
    }
    let io = Arc::new(Io::new());
    let opened = Arc::new(AtomicUsize::new(0));
    let mut runner = Runner::new(pool.clone(), BOT, run());
    runner
        .probes_mut()
        .insert(ready.clone(), ready_probe(&pool, &ready, &io).await);
    let mut turn = ChannelTurn::new(
        runner,
        {
            let (io, opened) = (Arc::clone(&io), Arc::clone(&opened));
            Box::new(move || {
                opened.fetch_add(1, Ordering::SeqCst);
                Some(Arc::clone(&io))
            })
        },
        CHANNEL,
        path,
    );
    if broken && matches!(failure, Failure::Open) {
        let blocked = dir.path().join("blocked-parent");
        std::fs::write(&blocked, b"a file is not a sidecar directory").unwrap();
        *turn.sidecar_mut() = blocked.join("provenance.jsonl");
    } else {
        if broken && matches!(failure, Failure::Activation) {
            log.fail_after = Some(0);
        }
        *turn.log_slot() = Some(log);
    }
    turn.turn(&mut writer).await;
    assert_eq!(io.posts.load(Ordering::SeqCst), usize::from(!broken));
    assert_eq!(writer.prepared, usize::from(!broken));
    assert_eq!(opened.load(Ordering::SeqCst), usize::from(!broken));
    if broken {
        assert!(!writer.live.load(Ordering::SeqCst));
        assert_eq!(
            o_piece_attempts::attempts(&pool, &ready)
                .await
                .unwrap()
                .len(),
            1
        );
        if matches!(failure, Failure::Admission | Failure::Resume) {
            assert!(
                o_piece_delivery::load(&pool, &candidate)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(
                o_piece_delivery::load(&pool, &ready)
                    .await
                    .unwrap()
                    .is_some()
            );
        }
        if matches!(failure, Failure::IdentityConflict) {
            conflict_turns(
                pool.clone(),
                &mut turn,
                &mut writer,
                &io,
                &opened,
                &candidate,
                &ready,
            )
            .await;
        }
    }
    pool.close().await;
    db.drop().await;
}

async fn conflict_turns(
    pool: PgPool,
    turn: &mut ChannelTurn<Io>,
    writer: &mut Writer,
    io: &Io,
    opened: &AtomicUsize,
    candidate: &PieceKey,
    ready: &PieceKey,
) {
    let record = writer.store.ledger().piece(0).unwrap().clone();
    let original = o_piece_attempts::attempts(&pool, candidate).await.unwrap();
    let ready_original = o_piece_attempts::attempts(&pool, ready).await.unwrap();
    let admitted: BTreeSet<_> = o_piece_delivery::admitted_keys(&pool, CHANNEL)
        .await
        .unwrap()
        .into_iter()
        .collect();

    // Reopen the same durable sidecar; an unresolved collision must hold the next turn too.
    *turn.log_slot() = None;
    turn.turn(writer).await;
    assert_eq!(
        io.posts.load(Ordering::SeqCst),
        0,
        "the restored turn stays blocked until canonical identity is repaired"
    );
    assert_eq!(writer.prepared, 0);
    assert_eq!(opened.load(Ordering::SeqCst), 0);
    assert!(!writer.live.load(Ordering::SeqCst));
    assert_eq!(
        o_piece_attempts::attempts(&pool, ready).await.unwrap(),
        ready_original
    );
    assert_eq!(
        o_piece_attempts::attempts(&pool, candidate).await.unwrap(),
        original
    );
    assert_eq!(
        turn.log_slot()
            .as_ref()
            .unwrap()
            .state()
            .pending()
            .collect::<Vec<_>>(),
        [0]
    );
    assert_eq!(
        RepostHook::<Writer>::original(turn, 0, record.clone()).await,
        OriginalGate::Admitted
    );

    let repaired = repair_identity_conflict(&pool, candidate, &record).await;
    *turn.log_slot() = None;
    turn.turn(writer).await;
    assert_eq!(io.posts.load(Ordering::SeqCst), 1);
    assert_eq!(writer.prepared, 1);
    assert_eq!(opened.load(Ordering::SeqCst), 1);
    assert!(
        turn.log_slot()
            .as_ref()
            .unwrap()
            .state()
            .pending()
            .next()
            .is_none()
    );
    assert_eq!(
        o_piece_attempts::attempts(&pool, candidate).await.unwrap(),
        original
    );
    let ready_slots: Vec<_> = o_piece_attempts::attempts(&pool, ready)
        .await
        .unwrap()
        .iter()
        .map(|attempt| attempt.slot)
        .collect();
    assert_eq!(ready_slots, [0, 1]);
    assert_eq!(
        RepostHook::<Writer>::original(turn, 0, record.clone()).await,
        OriginalGate::Admitted
    );
    let retained: BTreeSet<_> = o_piece_delivery::admitted_keys(&pool, CHANNEL)
        .await
        .unwrap()
        .into_iter()
        .collect();
    assert_eq!(retained, admitted);
    assert_eq!(
        o_piece_delivery::load(&pool, candidate).await.unwrap(),
        Some(repaired)
    );
}

async fn repair_identity_conflict(
    pool: &PgPool,
    candidate: &PieceKey,
    record: &PieceRecord,
) -> DeliveryRow {
    let conflicted = o_piece_delivery::load(pool, candidate)
        .await
        .unwrap()
        .unwrap();
    let payload_hash = payload_sha256(&record.payload);
    assert_eq!(
        conflicted.conflict_sha256.as_deref(),
        Some(payload_hash.as_str())
    );
    // Repair only canonical identity, keeping the admitted key and every spent attempt.
    let repaired = sqlx::query(
        "UPDATE o_piece_delivery SET payload = $1, payload_sha256 = $2,
         conflict_sha256 = NULL, conflict_at = NULL, revision = revision + 1, updated_at = NOW()
         WHERE channel_id = $3 AND provider = 'claude' AND native_key = 'candidate'
         AND kind = 'body' AND piece_index = 0 AND payload_sha256 = $4
         AND conflict_sha256 = $2 AND revision = $5",
    )
    .bind(&record.payload)
    .bind(&payload_hash)
    .bind(CHANNEL.to_string())
    .bind(&conflicted.payload_sha256)
    .bind(conflicted.revision)
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(repaired.rows_affected(), 1);
    let mut expected = conflicted;
    expected.payload = record.payload.clone();
    expected.payload_sha256 = payload_hash;
    expected.conflict_sha256 = None;
    expected.revision += 1;
    expected
}


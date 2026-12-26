use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use sqlx::Row;
use sqlx::postgres::PgPool;
use tokio::time::Instant;
use tracing::Instrument as _;

use super::admission::{
    Admitter, AdoptError, ApprovedRejected, Candidate, OriginalGate, PriorBudget, classify,
};
use super::dispatch::{self, Admission, DispatchPermit, GuardReason, RepostWriter};
use super::io::probe::evidence::{EvidenceScope, NotFoundEvidence, RunScope};
use super::io::probe::matcher::AttributionSnapshot;
use super::io::probe::{ProbeRead, ProbeSession, Progress};
use super::o_piece_attempts::{self, GrantOutcome, GrantRequest, Intent};
use super::o_piece_delivery::{
    self, AdmitOutcome, Failure, LedgerError, PieceKey, ReceiptOutcome, kind_name, provider_name,
};
use super::projection::ReceiptOverlay;
use super::provenance::{ProvenanceEntry, ProvenanceLog};
use super::send::BoundedTransport;
use crate::services::tui_o::payload::echo_text;
use crate::services::tui_o::shadow::UnitKey;
use crate::services::tui_o::store::ledger::{LedgerState, PieceOutcome, PieceRecord};

pub(crate) const GRANT_TTL: Duration = Duration::from_secs(180);

pub(crate) const QUIET_REFRESH: Duration = Duration::from_secs(30);

pub trait ApprovalCheck {
    fn current(&self, approval_id: &str, approved: &ApprovedRejected) -> Result<(), String>;
}

pub enum DispatchIntent<'a> {
    Auto(Box<NotFoundEvidence>),
    OperatorResume {
        approval_id: String,
        approved: ApprovedRejected,
        prior: PriorBudget,
        check: &'a (dyn ApprovalCheck + Sync),
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum TurnStep {
    Dispatch,
    Legacy,
    Wait,
    Done,
    Stopped,
}

pub fn turn_step<L>(admission: &Admission<L>) -> TurnStep {
    match admission {
        Admission::Granted { .. } => TurnStep::Dispatch,
        Admission::LegacyOff => TurnStep::Legacy,
        Admission::WaitForOpen | Admission::ObserveOnly => TurnStep::Wait,
        Admission::AlreadyResolved | Admission::CapReached | Admission::CapUnknown => {
            TurnStep::Done
        }
        Admission::GuardRejected(GuardReason::LeaseBusy | GuardReason::NoGateway) => TurnStep::Wait,
        Admission::GuardRejected(GuardReason::Writer(_) | GuardReason::Approval(_)) => {
            TurnStep::Stopped
        }
    }
}

#[derive(Debug, Default)]
pub struct TickReport {
    pub ready: Vec<NotFoundEvidence>,
    pub recorded: Vec<(u64, ReceiptOutcome)>,
    pub(crate) waiting: Vec<(PieceKey, String)>,
    pub(crate) settled: bool,
    pub(crate) urgent: bool,
    pub(crate) due: Option<Instant>,
    pub(crate) unscheduled: bool,
}

impl TickReport {
    fn idle(&self) -> bool {
        self.settled && self.ready.is_empty() && self.waiting.is_empty() && self.recorded.is_empty()
    }
}

#[derive(Debug)]
pub enum Tick {
    Ran(TickReport),
}

pub struct Runner {
    pool: PgPool,
    sender_id: u64,
    run: RunScope,
    probes: BTreeMap<PieceKey, (EvidenceScope, ProbeSession)>,
}

impl Runner {
    pub fn new(pool: PgPool, sender_id: u64, run: RunScope) -> Self {
        Self {
            pool,
            sender_id,
            run,
            probes: BTreeMap::new(),
        }
    }

    fn admitter(&self) -> Admitter<'_> {
        Admitter::new(&self.pool, &self.run.holder, self.sender_id)
    }

    async fn receipts(&self, channel: u64, keys: &[PieceKey]) -> Option<BTreeMap<u64, PieceKey>> {
        let sql = "SELECT message_id, provider, native_key, kind, piece_index \
                   FROM o_piece_receipts WHERE channel_id = $1";
        let rows = sqlx::query(sql)
            .bind(channel.to_string())
            .fetch_all(&self.pool)
            .await
            .ok()?;
        let mut receipts = BTreeMap::new();
        for row in rows {
            let id = u64::try_from(row.try_get::<i64, _>("message_id").ok()?).ok()?;
            let (provider, kind): (String, String) =
                (row.try_get("provider").ok()?, row.try_get("kind").ok()?);
            let (native, index): (String, i64) = (
                row.try_get("native_key").ok()?,
                row.try_get("piece_index").ok()?,
            );
            let owner = keys.iter().find(|key| {
                let unit = key.unit();
                provider_name(unit.provider) == provider
                    && kind_name(unit.kind) == kind
                    && unit.native_key == native
                    && i64::from(key.piece_index()) == index
            })?;
            receipts.insert(id, owner.clone());
        }
        Some(receipts)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn tick_for_test(
        &mut self,
        channel: u64,
        reader: &impl ProbeRead,
        proof_ids: &[u64],
        settled_at: Instant,
    ) -> Result<Tick, LedgerError> {
        self.tick(channel, reader, proof_ids, settled_at).await
    }

    pub(crate) async fn tick(
        &mut self,
        channel: u64,
        reader: &impl ProbeRead,
        proof_ids: &[u64],
        settled_at: Instant,
    ) -> Result<Tick, LedgerError> {
        let mut report = TickReport::default();
        let keyed = o_piece_delivery::tick_keys(&self.pool, channel).await?;
        let mut rows = Vec::new();
        for (key, needs_tick) in &keyed {
            if !*needs_tick {
                self.probes.remove(key);
                continue;
            }
            o_piece_attempts::settle_expired(&self.pool, key).await?;
            if let Some(row) = o_piece_delivery::load(&self.pool, key).await? {
                rows.push((row, o_piece_attempts::attempts(&self.pool, key).await?));
            }
        }
        let keys: Vec<_> = keyed.into_iter().map(|(key, _)| key).collect();
        let receipts = if keys.is_empty() {
            Some(BTreeMap::new())
        } else {
            self.receipts(channel, &keys).await
        };
        let mut slots = rows.iter().flat_map(|(_, attempts)| attempts);
        report.settled = receipts.is_some() && slots.all(|attempt| attempt.result.is_some());
        let resolved = |key: &PieceKey| {
            receipts
                .as_ref()
                .is_some_and(|receipts| receipts.values().any(|owner| owner == key))
        };
        for (row, attempts) in &rows {
            let key = &row.key;
            if resolved(key) {
                self.probes.remove(key);
                continue;
            }
            let scope = match EvidenceScope::of(row, attempts, &self.run) {
                Ok(scope) => scope,
                Err(slot) => {
                    self.probes.remove(key);
                    report.urgent = true;
                    report
                        .waiting
                        .push((key.clone(), format!("slot {slot} is open")));
                    continue;
                }
            };
            let snapshot = match &receipts {
                Some(receipts) => AttributionSnapshot::Known {
                    receipts: receipts.clone(),
                    same_payload: rows
                        .iter()
                        .filter(|(other, _)| other.key != *key && !resolved(&other.key))
                        .filter(|(other, _)| echo_text(&other.payload) == echo_text(&row.payload))
                        .map(|(other, _)| other.key.clone())
                        .collect(),
                },
                None => AttributionSnapshot::Unknown("receipts unreadable".into()),
            };
            let entry = self.probes.entry(key.clone()).or_insert_with(|| {
                let session = ProbeSession::new(scope.clone(), proof_ids.to_vec(), settled_at);
                (scope.clone(), session)
            });
            if entry.0 != scope {
                let session = ProbeSession::new(scope.clone(), proof_ids.to_vec(), settled_at);
                *entry = (scope, session);
            }
            entry.1.update_proof_ids(proof_ids);
            let progress = entry.1.advance(reader, &self.run, &snapshot).await;
            for found in entry.1.attribution().found.values() {
                let outcome = o_piece_delivery::record_receipt(&self.pool, &found.receipt).await?;
                report.recorded.push((found.receipt.message_id, outcome));
            }
            match &progress {
                Progress::Waiting { until: at } | Progress::FirstPassDone { second_from: at } => {
                    report.due = Some(report.due.map_or(*at, |due| due.min(*at)));
                }
                Progress::Partial => report.urgent = true,
                Progress::Present | Progress::Incomplete(_) | Progress::Absent(_) => {
                    report.unscheduled = true;
                }
            }
            match progress {
                Progress::Absent(evidence) => report.ready.push(*evidence),
                other => report.waiting.push((key.clone(), format!("{other:?}"))),
            }
        }
        Ok(Tick::Ran(report))
    }

    pub async fn try_next_dispatch<W: RepostWriter>(
        &mut self,
        writer: &mut W,
        intent: DispatchIntent<'_>,
    ) -> Result<Admission<W::Lease>, LedgerError> {
        let asked = Instant::now();
        if !writer.settle_open().await {
            return Ok(Admission::WaitForOpen);
        }
        if let Err(reason) = writer.guard() {
            return Ok(Admission::GuardRejected(GuardReason::Writer(reason)));
        }
        let Some(lease) = writer.try_lease() else {
            return Ok(Admission::GuardRejected(GuardReason::LeaseBusy));
        };
        if writer.gate().current().epoch().is_none() {
            return Ok(Admission::GuardRejected(GuardReason::NoGateway));
        }
        let (row, expected_revision, intent) = match intent {
            DispatchIntent::Auto(evidence) => {
                let key = &evidence.scope().key;
                let Some(row) = o_piece_delivery::load(&self.pool, key).await? else {
                    return Ok(Admission::ObserveOnly);
                };
                let attempts = o_piece_attempts::attempts(&self.pool, key).await?;
                if !evidence.validate_current(&row, &attempts, &self.run) {
                    return Ok(Admission::ObserveOnly);
                }
                (row, evidence.scope().row_revision, Intent::AutoReconfirm)
            }
            DispatchIntent::OperatorResume {
                approval_id,
                approved,
                prior,
                check,
            } => {
                if let Err(reason) = check.current(&approval_id, &approved) {
                    return Ok(Admission::GuardRejected(GuardReason::Approval(reason)));
                }
                let admitter = self.admitter();
                let row = match admitter.adopt_operator(&approved, prior).await? {
                    AdmitOutcome::Admitted(row) | AdmitOutcome::Existing(row) => row,
                    AdmitOutcome::IdentityConflict(_) => {
                        let reason = "another payload holds the key".to_owned();
                        return Ok(Admission::GuardRejected(GuardReason::Approval(reason)));
                    }
                };
                let revision = row.revision;
                (row, revision, Intent::OperatorResume { approval_id })
            }
        };
        if let Err(reason) = writer.guard() {
            return Ok(Admission::GuardRejected(GuardReason::Writer(reason)));
        }
        let auto = matches!(intent, Intent::AutoReconfirm);
        let request = GrantRequest {
            key: &row.key,
            expected_revision,
            intent,
            owner: &self.run.holder,
            run_id: &self.run.run,
            ttl: GRANT_TTL,
        };
        Ok(match o_piece_attempts::grant(&self.pool, request).await? {
            GrantOutcome::Granted(grant) => {
                let permit = DispatchPermit::new(grant, row.payload, asked + GRANT_TTL);
                Admission::Granted { permit, lease }
            }
            GrantOutcome::NotAdmitted if auto => Admission::ObserveOnly,
            GrantOutcome::NotAdmitted => Admission::LegacyOff,
            GrantOutcome::Resolved | GrantOutcome::Failed(Failure::Excluded) => {
                Admission::AlreadyResolved
            }
            GrantOutcome::Failed(Failure::CapUnknown) => Admission::CapUnknown,
            GrantOutcome::Failed(
                Failure::NotFound | Failure::UnknownAtCap | Failure::Rejected | Failure::Cap,
            ) => Admission::CapReached,
            GrantOutcome::Stale { .. } => Admission::ObserveOnly,
            GrantOutcome::Open { .. } => Admission::WaitForOpen,
            GrantOutcome::CapReached => Admission::CapReached,
        })
    }
}

pub trait TurnWriter: RepostWriter + Send {
    fn channel(&self) -> u64;
    fn ledger(&mut self) -> &LedgerState;
    fn withholds(&mut self, unit: &UnitKey) -> bool {
        self.ledger().excluded(unit).is_some()
    }
    fn set_live(&self, live: bool);
}

pub type Turned<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait RepostHook<W>: Send {
    fn turn<'a>(&'a mut self, writer: &'a mut W) -> Turned<'a, ()>;
    fn original(&mut self, serial: u64, record: PieceRecord) -> Turned<'_, OriginalGate>;
    fn receipts(&mut self) -> Turned<'_, ReceiptOverlay>;
    fn wake(&mut self) {}
}

type DbKey = (String, u16, String);
type ActiveSnapshot = (Instant, Arc<BTreeSet<u64>>);
type SharedActiveSlot = Arc<tokio::sync::Mutex<Option<ActiveSnapshot>>>;

static SHARED_ACTIVE: LazyLock<Mutex<HashMap<DbKey, SharedActiveSlot>>> =
    LazyLock::new(Default::default);

fn pool_db_key(pool: &PgPool) -> DbKey {
    let options = pool.connect_options();
    let db = options
        .get_database()
        .unwrap_or_else(|| options.get_username());
    (
        options.get_host().to_owned(),
        options.get_port(),
        db.to_owned(),
    )
}

async fn shared_channel_idle(
    pool: &PgPool,
    channel: u64,
    now: Instant,
    checked_at: Instant,
) -> Option<Instant> {
    let slot = {
        let mut cache = SHARED_ACTIVE
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if cache.len() > 64 {
            cache.clear();
        }
        Arc::clone(cache.entry(pool_db_key(pool)).or_default())
    };
    let mut guard = slot.lock().await;
    if let Some((fetched_at, active)) = guard.as_ref()
        && *fetched_at > checked_at
        && now >= *fetched_at
        && now.saturating_duration_since(*fetched_at) < QUIET_REFRESH
    {
        return (!active.contains(&channel)).then_some(*fetched_at);
    }
    let active = Arc::new(o_piece_delivery::active_channels(pool).await.ok()?);
    let fetched_at = now;
    *guard = Some((fetched_at, Arc::clone(&active)));
    (!active.contains(&channel)).then_some(fetched_at)
}

#[derive(PartialEq)]
struct Inputs {
    frontier: u64,
    latest: Vec<u64>,
    generation: Option<u64>,
    admitted: bool,
    unresolved: bool,
}

struct QuietMark {
    inputs: Inputs,
    checked_at: Instant,
    until: Instant,
    idle: bool,
}

impl QuietMark {
    fn holds(&self, inputs: &Inputs, now: Instant) -> bool {
        !inputs.admitted && self.inputs == *inputs && now < self.until
    }

    fn holds_fast(&self, ledger: &LedgerState, now: Instant) -> bool {
        !self.inputs.admitted
            && !self.inputs.unresolved
            && ledger.unresolved().is_none()
            && self.inputs.frontier == ledger.next_serial()
            && now < self.until
    }
}

pub(crate) type OpenTransport<T> = Box<dyn FnMut() -> Option<Arc<T>> + Send>;

pub struct ChannelTurn<T> {
    runner: Runner,
    open: OpenTransport<T>,
    io: Option<Arc<T>>,
    channel: u64,
    sidecar: PathBuf,
    log: Option<ProvenanceLog>,
    activated: bool,
    quiet: Option<QuietMark>,
    strikes: u32,
    scanned_frontier: u64,
    candidates: BTreeSet<u64>,
    scanned_anchor: u64,
    recent_posted: Vec<u64>,
}

impl<T: BoundedTransport + ProbeRead + Send + Sync + 'static> ChannelTurn<T> {
    pub fn new(runner: Runner, open: OpenTransport<T>, channel: u64, sidecar: PathBuf) -> Self {
        Self {
            runner,
            open,
            io: None,
            channel,
            sidecar,
            log: None,
            activated: false,
            quiet: None,
            strikes: 0,
            scanned_frontier: 0,
            candidates: BTreeSet::new(),
            scanned_anchor: 0,
            recent_posted: Vec::new(),
        }
    }

    fn log(&mut self, frontier: u64) -> Option<&mut ProvenanceLog> {
        if self.log.is_none() {
            self.quiet = None;
            if let Some(dir) = self.sidecar.parent() {
                std::fs::create_dir_all(dir).ok()?;
            }
            self.log = ProvenanceLog::open(&self.sidecar).ok();
            self.activated = false;
        }
        if !self.activated {
            if self.log.as_mut()?.activate(frontier).is_err() {
                self.log = None;
                return None;
            }
            self.activated = true;
        }
        self.log.as_mut()
    }

    async fn run<W: TurnWriter>(&mut self, writer: &mut W) {
        let now = Instant::now();
        if let Some(mark) = self.quiet.as_ref()
            && self.activated
            && self.log.is_some()
            && mark.holds_fast(writer.ledger(), now)
        {
            return;
        }
        writer.set_live(true);
        if writer.guard().is_err() {
            writer.set_live(false);
            return;
        }
        let Some(inputs) = self.admit(writer).await else {
            writer.set_live(false);
            return;
        };
        let idle_due = if let Some(mark) = self.quiet.take() {
            if mark.holds(&inputs, now) {
                self.quiet = Some(mark);
                return;
            }
            if mark.inputs != inputs {
                self.strikes = 0;
                None
            } else if mark.idle && !inputs.admitted {
                Some(mark.checked_at)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(checked_at) = idle_due
            && let Some(fetched_at) =
                shared_channel_idle(&self.runner.pool, self.channel, now, checked_at).await
        {
            self.quiet = Some(QuietMark {
                inputs,
                checked_at: fetched_at,
                until: fetched_at + QUIET_REFRESH,
                idle: true,
            });
            return;
        }
        if self.io.is_none() {
            self.io = (self.open)();
        }
        let Some(io) = self.io.clone() else {
            return;
        };
        let ticked_at = Instant::now();
        let ticked = self
            .runner
            .tick(self.channel, &*io, &self.recent_posted, ticked_at);
        let Ok(Tick::Ran(report)) = ticked.await else {
            return;
        };
        let quiet = self.quiet_until(&report);
        for evidence in report.ready {
            let key = &evidence.scope().key;
            if writer.withholds(key.unit()) {
                if let Err(error) = o_piece_delivery::exclude(&self.runner.pool, key).await {
                    tracing::warn!(channel = self.channel, %error, "[tui_o] re-post exclusion failed");
                    return;
                }
                continue;
            }
            let intent = DispatchIntent::Auto(Box::new(evidence));
            let admitted = self.runner.try_next_dispatch(writer, intent);
            let Ok(admission) = admitted.await else {
                return;
            };
            match (turn_step(&admission), admission) {
                (TurnStep::Dispatch, Admission::Granted { permit, lease }) => {
                    let started = dispatch::start(writer, permit, lease, &*io).await;
                    if let Err(error) = started.finish(writer, &self.runner.pool).await {
                        tracing::warn!(channel = self.channel, %error, "[tui_o] re-post settle failed");
                    }
                    return;
                }
                (TurnStep::Stopped, _) => return,
                _ => {}
            }
        }
        if let Some((until, idle)) = quiet {
            self.quiet = Some(QuietMark {
                inputs,
                checked_at: ticked_at,
                until,
                idle,
            });
        }
    }

    fn quiet_until(&mut self, report: &TickReport) -> Option<(Instant, bool)> {
        let now = Instant::now();
        if report.idle() {
            self.strikes = 0;
            return Some((now + QUIET_REFRESH, true));
        }
        if report.urgent || !report.settled || !report.recorded.is_empty() {
            return None;
        }
        let mut until = now + QUIET_REFRESH;
        if report.unscheduled {
            let backoff = Duration::from_secs(1 << self.strikes.min(5));
            until = until.min(now + backoff);
            self.strikes = self.strikes.saturating_add(1);
        }
        Some((report.due.map_or(until, |due| until.min(due)), false))
    }

    fn scan_latest<'ledger>(
        &mut self,
        ledger: &'ledger LedgerState,
    ) -> BTreeMap<u64, &'ledger PieceRecord> {
        let frontier = ledger.next_serial();
        if frontier < self.scanned_frontier || ledger.violation().is_some() {
            self.scanned_frontier = 0;
            self.candidates.clear();
            self.recent_posted.clear();
        }
        let mut latest = BTreeMap::new();
        let recent = &mut self.recent_posted;
        let mut keep = |serial| {
            let Some(piece) = ledger.piece(serial) else {
                return false;
            };
            if let Some(PieceOutcome::Posted(id)) = piece.outcome {
                note_posted(recent, id);
                return false;
            }
            let Some((at, _)) = ledger.latest_piece(&piece.unit_key, piece.piece_index) else {
                return true;
            };
            if at == serial
                && !matches!(
                    piece.outcome,
                    Some(PieceOutcome::Rejected(_) | PieceOutcome::NotSent)
                )
            {
                latest.insert(serial, piece);
            }
            at <= serial
        };
        self.candidates.retain(|&serial| keep(serial));
        for serial in self.scanned_frontier..frontier {
            if keep(serial) {
                self.candidates.insert(serial);
            }
        }
        let anchor = ledger.anchor();
        if self.scanned_frontier != 0
            && self.scanned_anchor != anchor
            && self.recent_posted.first() != Some(&anchor)
        {
            self.recent_posted = proof_ids(ledger);
        }
        self.scanned_frontier = frontier;
        self.scanned_anchor = anchor;
        latest
    }

    async fn admit<W: TurnWriter>(&mut self, writer: &mut W) -> Option<Inputs> {
        let ledger = writer.ledger();
        let frontier = ledger.next_serial();
        let unresolved = ledger.unresolved().is_some();
        let latest = self.scan_latest(ledger);
        self.log(frontier)?;
        let log = self.log.as_mut()?;
        let generation = log.state().activation().map(|at| at.generation);
        let admitter = self.runner.admitter();
        let backlog = match super::admission::report_backlog(
            log,
            latest.iter().map(|(&serial, &record)| (serial, record)),
        ) {
            Ok(backlog) => backlog,
            Err(error) => {
                tracing::warn!(channel = self.channel, %error, "[tui_o] re-post backlog report failed");
                self.log = None;
                return None;
            }
        };
        if !backlog.is_empty() {
            tracing::warn!(channel = self.channel, count = backlog.len(), pieces = ?backlog,
                "[tui_o] re-post backlog retained");
        }
        let resumed = admitter
            .resume_pending(log, |serial| latest.get(&serial).copied())
            .await;
        let sidecar =
            |result: &Result<_, AdoptError>| matches!(result, Err(AdoptError::Sidecar(_)));
        let mut torn = resumed.iter().any(|(_, result)| sidecar(result));
        let accepted = |result: &Result<_, AdoptError>| {
            matches!(
                result,
                Ok(AdmitOutcome::Admitted(_) | AdmitOutcome::Existing(_))
            )
        };
        if resumed.iter().any(|(_, result)| !accepted(result)) {
            if torn {
                self.log = None;
            }
            return None;
        }
        let mut admitted = !resumed.is_empty();
        for (&serial, &record) in &latest {
            let Candidate::Eligible(original) = classify(serial, record, log.state()) else {
                continue;
            };
            let adopted = admitter.adopt_uncertain(log, &original).await;
            admitted = true;
            torn |= sidecar(&adopted);
            if !accepted(&adopted) {
                if torn {
                    self.log = None;
                }
                return None;
            }
        }
        Some(Inputs {
            frontier,
            latest: latest.into_keys().collect(),
            generation,
            admitted,
            unresolved,
        })
    }

    async fn receipt_overlay(&mut self) -> ReceiptOverlay {
        let (pool, sender) = (&self.runner.pool, self.runner.sender_id);
        ReceiptOverlay::load(pool, self.channel, sender).await
    }

    async fn original_gate(&mut self, serial: u64, record: PieceRecord) -> OriginalGate {
        let channel = self.channel;
        let admitter = self.runner.admitter();
        let keys = admitter.admitted_keys(channel).await;
        let gate = keys.original(&record.unit_key, record.piece_index);
        if gate != OriginalGate::SendLocal {
            return gate;
        }
        if ProvenanceEntry::intent(serial, &record, 0).is_none() {
            return gate;
        }
        let Some(log) = self.log(serial) else {
            return OriginalGate::Unknown;
        };
        let generation = log
            .state()
            .activation()
            .map(|activation| activation.generation);
        let Some(intent) =
            generation.and_then(|generation| ProvenanceEntry::intent(serial, &record, generation))
        else {
            return OriginalGate::Unknown;
        };
        if log.append(intent).is_err() {
            self.log = None;
            return OriginalGate::Unknown;
        }
        self.quiet = None;
        OriginalGate::SendPgManaged
    }
}

fn proof_ids(ledger: &LedgerState) -> Vec<u64> {
    let mut posted = Vec::new();
    for serial in 0..ledger.next_serial() {
        if let Some(piece) = ledger.piece(serial)
            && let Some(PieceOutcome::Posted(id)) = piece.outcome
        {
            note_posted(&mut posted, id);
        }
    }
    posted
}

fn note_posted(posted: &mut Vec<u64>, id: u64) {
    let index = posted.partition_point(|&old| old >= id);
    if index < 3 {
        posted.insert(index, id);
        posted.truncate(3);
    }
}

impl<T, W> RepostHook<W> for ChannelTurn<T>
where
    T: BoundedTransport + ProbeRead + Send + Sync + 'static,
    W: TurnWriter,
{
    fn turn<'a>(&'a mut self, writer: &'a mut W) -> Turned<'a, ()> {
        Box::pin(
            self.run(writer)
                .instrument(crate::logging::pg_census::path("tui_o.repost")),
        )
    }

    fn original(&mut self, serial: u64, record: PieceRecord) -> Turned<'_, OriginalGate> {
        Box::pin(self.original_gate(serial, record))
    }

    fn receipts(&mut self) -> Turned<'_, ReceiptOverlay> {
        Box::pin(self.receipt_overlay())
    }

    fn wake(&mut self) {
        self.quiet = None;
        self.strikes = 0;
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Runner {
    pub fn probes_mut(&mut self) -> &mut BTreeMap<PieceKey, (EvidenceScope, ProbeSession)> {
        &mut self.probes
    }
}

#[cfg(any(test, feature = "test-support"))]
impl<T: BoundedTransport + ProbeRead + Send + Sync + 'static> ChannelTurn<T> {
    pub fn runner_mut(&mut self) -> &mut Runner {
        &mut self.runner
    }

    pub fn sidecar_mut(&mut self) -> &mut PathBuf {
        &mut self.sidecar
    }

    pub fn log_slot(&mut self) -> &mut Option<ProvenanceLog> {
        &mut self.log
    }

    pub fn fail_log_after(&mut self, frontier: u64, cut: Option<usize>) {
        self.log(frontier).expect("sidecar opens").fail_after = cut;
    }
}

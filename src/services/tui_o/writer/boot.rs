use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use super::ReplaySummary;
use super::pieces::UnitDeriver;
use crate::services::tui_o::shadow::ShadowProvider;
use crate::services::tui_o::store::RecoveryCosts;
use crate::services::tui_o::store::ledger::{LedgerBytes, LedgerState};

#[derive(Clone)]
pub(super) struct Trace(Arc<Run>);

struct Run {
    channel: u64,
    provider: Option<ShadowProvider>,
    generation: u64,
    attempt: u32,
    started: Instant,
    post: AtomicBool,
    posted: AtomicBool,
    drain: AtomicBool,
    done: AtomicU64,
}

mod details {
    use super::{Duration, LedgerBytes, RecoveryCosts, ReplaySummary};
    use std::collections::BTreeMap;

    #[derive(Clone, Debug, Default)]
    pub struct ResumeReplayCosts {
        pub sources: usize,
        pub spool_calls: u64,
        pub spool: Duration,
        pub derive: Duration,
        pub source_open_verify: Duration,
        pub source_opens: u64,
        pub source_prefix_bytes: u64,
        pub postprocess: Duration,
        pub replay_branches: BTreeMap<&'static str, (usize, u64)>,
        pub backfill_branches: BTreeMap<&'static str, usize>,
    }

    #[derive(Clone, Debug, Default)]
    pub struct Details {
        pub records: u64,
        pub done: u64,
        pub prepared: u64,
        pub serial: u64,
        pub msg_id: u64,
        pub epoch: u64,
        pub replay: ReplaySummary,
        pub resume_replay: Option<ResumeReplayCosts>,
        pub(in crate::services::tui_o) recovery: Option<RecoveryCosts>,
        pub(in crate::services::tui_o) ledger_bytes: Option<LedgerBytes>,
        pub(in crate::services::tui_o) sealed_bytes: Option<usize>,
    }
}
pub(super) use details::Details;

pub(super) struct ResumeReplay {
    started: Instant,
    postprocess: Option<(Instant, Duration)>,
    pub records: u64,
    pub costs: details::ResumeReplayCosts,
    pub backfill: Vec<Backfill>,
}

pub(super) struct Backfill {
    pub through: u64,
    pub prefix_hash: String,
    pub source: crate::services::tui_o::shadow::SourceId,
    pub scope: crate::services::tui_o::store::ledger::settlement::ReplayScope,
    pub replay_ends: Vec<String>,
    pub holes: Vec<std::ops::Range<u64>>,
    pub settled: bool,
    pub full_replay: bool,
}

impl ResumeReplay {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            postprocess: None,
            records: 0,
            costs: details::ResumeReplayCosts::default(),
            backfill: Vec::new(),
        }
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    pub fn begin_postprocess(&mut self) {
        self.postprocess = Some((Instant::now(), self.costs.source_open_verify));
    }
}

pub(super) fn add_elapsed<T>(total: &mut Duration, operation: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let result = operation();
    *total += started.elapsed();
    result
}

impl Trace {
    pub(super) fn new(
        channel: u64,
        provider: Option<ShadowProvider>,
        generation: u64,
        attempt: u32,
    ) -> Self {
        Self(Arc::new(Run {
            channel,
            provider,
            generation,
            attempt,
            started: Instant::now(),
            post: AtomicBool::new(false),
            posted: AtomicBool::new(false),
            drain: AtomicBool::new(false),
            done: AtomicU64::new(0),
        }))
    }

    pub(super) fn attempt(&self, attempt: u32) -> Self {
        if self.0.attempt == attempt {
            self.clone()
        } else {
            Self::new(self.0.channel, self.0.provider, self.0.generation, attempt)
        }
    }

    pub(super) fn phase(&self, stage: &'static str) -> Phase {
        self.emit(stage, "start", 0, Details::default());
        Phase {
            trace: self.clone(),
            stage,
            started: Instant::now(),
            finished: false,
        }
    }

    pub(super) fn first_drain(&self) -> Option<Phase> {
        (!self.0.drain.swap(true, Ordering::Relaxed)).then(|| self.phase("first_drain"))
    }

    pub(super) fn drained(&self) {
        self.0.done.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn done(&self) -> u64 {
        self.0.done.load(Ordering::Relaxed)
    }

    pub(super) fn first_post(&self, serial: u64, epoch: u64) {
        if !self.0.post.swap(true, Ordering::Relaxed) {
            self.emit(
                "first_post",
                "ok",
                0,
                Details {
                    serial,
                    epoch,
                    ..Details::default()
                },
            );
        }
    }

    pub(super) fn posted(&self, ledger: &LedgerState, serial: u64, msg_id: u64) {
        let epoch = ledger.piece(serial).map_or(0, |piece| piece.epoch);
        if !self.0.posted.swap(true, Ordering::Relaxed) {
            self.emit(
                "first_posted",
                "ok",
                0,
                Details {
                    serial,
                    msg_id,
                    epoch,
                    ..Details::default()
                },
            );
        }
    }

    pub(super) fn replay(
        &self,
        stage: &'static str,
        records: u64,
        summary: ReplaySummary,
        elapsed: u64,
    ) {
        self.emit(
            stage,
            "ok",
            elapsed,
            Details {
                records,
                replay: summary,
                ..Details::default()
            },
        );
    }

    pub(super) fn stale_backlog(&self, excluded: usize) {
        if excluded > 0 {
            let summary = ReplaySummary {
                excluded,
                ..ReplaySummary::default()
            };
            self.replay("stale_backlog", 0, summary, 0);
        }
    }

    pub(super) fn resume_replay(&self, mut replay: ResumeReplay, summary: Option<ReplaySummary>) {
        let finished = Instant::now();
        let elapsed = finished.duration_since(replay.started);
        if let Some((started, source_before)) = replay.postprocess {
            let source_during = replay.costs.source_open_verify - source_before;
            replay.costs.postprocess = finished
                .duration_since(started)
                .saturating_sub(source_during);
        }
        self.emit(
            "resume_replay",
            if summary.is_some() { "ok" } else { "stopped" },
            elapsed.as_millis() as u64,
            Details {
                records: replay.records,
                replay: summary.unwrap_or_default(),
                resume_replay: Some(replay.costs),
                ..Details::default()
            },
        );
    }

    fn emit(&self, stage: &'static str, status: &'static str, elapsed_ms: u64, details: Details) {
        let run = &self.0;
        let costs = details.resume_replay.as_ref();
        let ledger_bytes = details.ledger_bytes.as_ref();
        let recovery = details.recovery.as_ref();
        let provider = match run.provider {
            Some(ShadowProvider::Claude) => "claude",
            Some(ShadowProvider::Codex) => "codex",
            None => "unknown",
        };
        tracing::info!(
            channel = run.channel,
            provider,
            generation = run.generation,
            attempt = run.attempt,
            stage,
            status,
            elapsed_ms,
            boot_ms = run.started.elapsed().as_millis() as u64,
            records = details.records,
            sources = costs.map(|costs| costs.sources),
            spool_calls = costs.map(|costs| costs.spool_calls),
            spool_replay_ms = costs.map(|costs| costs.spool.as_millis() as u64),
            spool_scan_ms =
                costs.map(|costs| costs.spool.saturating_sub(costs.derive).as_millis() as u64),
            spool_derive_ms = costs.map(|costs| costs.derive.as_millis() as u64),
            source_open_verify_ms = costs.map(|costs| costs.source_open_verify.as_millis() as u64),
            source_opens = costs.map(|costs| costs.source_opens),
            source_prefix_bytes = costs.map(|costs| costs.source_prefix_bytes),
            ledger_recover_ms = recovery.map(|r| r.ledger.as_millis() as u64),
            spool_recover_ms = recovery.map(|r| r.spool.as_millis() as u64),
            spool_recover_records = recovery.map(|r| r.spool_records),
            spool_verified_segments = recovery.map(|r| r.segments.verified),
            spool_scanned_segments = recovery.map(|r| r.segments.scanned),
            spool_no_proof_sources = recovery.map(|r| r.segments.no_proof_sources),
            spool_ineligible_proof_sources = recovery.map(|r| r.segments.ineligible_proof_sources),
            spool_manifest_mismatch_sources =
                recovery.map(|r| r.segments.manifest_mismatch_sources),
            spool_uncovered_sources = recovery.map(|r| r.segments.uncovered_sources),
            spool_ledger_blocked_sources = recovery.map(|r| r.segments.ledger_blocked_sources),
            replay_branch_sources_records =
                costs.map(|c| tracing::field::debug(&c.replay_branches)),
            backfill_branch_sources = costs.map(|c| tracing::field::debug(&c.backfill_branches)),
            postprocess_ms = costs.map(|costs| costs.postprocess.as_millis() as u64),
            drain_steps = details.done,
            new_prepared = details.prepared,
            serial = details.serial,
            msg_id = details.msg_id,
            epoch = details.epoch,
            derived = details.replay.before,
            posted_skip = details.replay.posted,
            excluded_skip = details.replay.excluded,
            kept = details.replay.kept,
            deferred = details.replay.deferred,
            pieces_bytes_estimate = ledger_bytes.map(|bytes| bytes.pieces),
            latest_bytes_estimate = ledger_bytes.map(|bytes| bytes.latest),
            excluded_bytes_estimate = ledger_bytes.map(|bytes| bytes.excluded),
            gc_bytes_estimate = ledger_bytes.map(|bytes| bytes.gc),
            resolved_bytes_estimate = ledger_bytes.map(|bytes| bytes.resolved),
            notices_bytes_estimate = ledger_bytes.map(|bytes| bytes.notices),
            sealed_bytes_estimate = details.sealed_bytes,
            "[tui_o] writer boot stage"
        );
        #[cfg(any(test, feature = "test-support"))]
        EVENTS.with_borrow_mut(|events| {
            if let Some(events) = events {
                events.push(Event {
                    channel: run.channel,
                    stage,
                    status,
                    details,
                    elapsed_ms,
                });
            }
        });
    }
}

pub(super) struct Phase {
    trace: Trace,
    stage: &'static str,
    started: Instant,
    finished: bool,
}

impl Phase {
    pub(super) fn finish(self, status: &'static str) {
        self.finish_with(status, Details::default());
    }

    pub(super) fn finish_recover(self, status: &'static str, recovery: Option<RecoveryCosts>) {
        self.finish_with(
            status,
            Details {
                recovery,
                ..Details::default()
            },
        );
    }

    pub(super) fn finish_resume(
        self,
        status: &'static str,
        ledger: &LedgerState,
        deriver: &UnitDeriver,
    ) {
        self.finish_with(
            status,
            Details {
                ledger_bytes: Some(ledger.estimated_bytes()),
                sealed_bytes: Some(deriver.sealed_bytes()),
                ..Details::default()
            },
        );
    }

    pub(super) fn finish_with(mut self, status: &'static str, details: Details) {
        self.trace.emit(
            self.stage,
            status,
            self.started.elapsed().as_millis() as u64,
            details,
        );
        self.finished = true;
    }
}

impl Drop for Phase {
    fn drop(&mut self) {
        if !self.finished {
            self.trace.emit(
                self.stage,
                "cancelled",
                self.started.elapsed().as_millis() as u64,
                Details::default(),
            );
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Debug)]
pub struct Event {
    pub channel: u64,
    pub stage: &'static str,
    pub status: &'static str,
    pub details: Details,
    pub elapsed_ms: u64,
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static EVENTS: std::cell::RefCell<Option<Vec<Event>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
pub fn capture() {
    EVENTS.with_borrow_mut(|events| *events = Some(Vec::new()));
}

#[cfg(any(test, feature = "test-support"))]
pub fn events() -> Vec<Event> {
    EVENTS.with_borrow(|events| events.clone().unwrap_or_default())
}

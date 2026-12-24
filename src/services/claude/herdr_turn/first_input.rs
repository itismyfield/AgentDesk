//! The gated content write returns before Source and provider completion observation.
use super::*;
use crate::services::claude::host_poll_probe;
use crate::services::claude_tui::guarded_outcome::{self, SubmissionError};
use crate::services::{session_host, tui_o::shadow::capture::file_identity};

mod submitted {
    use super::{Attached, HerdrTarget};

    pub struct Submitted<T = HerdrTarget> {
        pub(crate) attached: Attached<T>,
        pub(super) transcript: String,
        pub(super) before: u64,
        pub(super) started_at: chrono::DateTime<chrono::Utc>,
    }
}

#[cfg(not(any(test, feature = "test-support")))]
pub(crate) use submitted::Submitted;
#[cfg(any(test, feature = "test-support"))]
pub use submitted::Submitted;

/// `None` when a stop closed the input before its first key.
pub(crate) type Written<T> = Result<Option<Submitted<T>>, SubmissionError>;

#[cfg(any(test, feature = "test-support"))]
impl Submitted {
    /// The transcript length before the write, for tests outside this module.
    pub fn before_for_test(&self) -> u64 {
        self.before
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Attached {
    /// An attached source built field by field, for tests outside `herdr_turn`.
    pub fn for_test(
        nonce: String,
        session_id: String,
        transcript: PathBuf,
        target: HerdrTarget,
        bound: bool,
        awaiting_clear: bool,
        physical: Option<(String, String)>,
    ) -> Self {
        Self {
            nonce,
            session_id,
            transcript,
            target,
            bound,
            resumed: false,
            awaiting_clear,
            physical,
            child: None,
        }
    }

    pub fn nonce_for_test(&self) -> &str {
        &self.nonce
    }

    pub fn session_id_for_test(&self) -> &str {
        &self.session_id
    }

    pub fn target_for_test(&self) -> &HerdrTarget {
        &self.target
    }
}

impl<T> Attached<T> {
    fn fresh_child(&self) -> Option<&dyn ChildExecution> {
        self.child
            .as_deref()
            .filter(|_| !self.bound && !self.awaiting_clear && !self.resumed)
    }

    fn admit_child(&self) -> Result<(), String> {
        let Some(child) = self.fresh_child() else {
            return Ok(());
        };
        let _permit = clear_epoch::current()
            .map(|scope| scope.check_epoch()?.begin_effect())
            .transpose()?;
        self.check_child(child, true)
    }

    fn check_child(&self, child: &dyn ChildExecution, publish: bool) -> Result<(), String> {
        let execution = (self.nonce.as_str(), self.physical.as_ref());
        let source = (self.session_id.as_str(), self.transcript.as_path());
        child.check_pending(execution, source, publish)
    }
}

pub(super) fn first_record(path: &Path, native: &str, identity: Option<(u64, u64)>) -> bool {
    use crate::services::claude_tui::source_verify::{
        FirstRecord, OpenedTranscript, observe_transcript,
    };
    matches!(observe_transcript(path),
        Ok(OpenedTranscript::Opened { file: SourceFileIdentity::Unix {dev, ino}, first: FirstRecord::Session(session) })
            if session == native && identity.is_none_or(|id| id == (dev, ino)))
}

/// Posts the hold's one notice row; keyed by execution and hold, so a repeat returns the row.
mod notice {
    pub type Notice = dyn Fn(&str) -> Result<i64, String> + Send + Sync;
}
#[cfg(not(any(test, feature = "test-support")))]
pub(crate) use notice::Notice;
#[cfg(any(test, feature = "test-support"))]
pub use notice::Notice;

pub(super) fn submit<T: Seat>(
    turn: &HerdrTurn<'_>,
    to: (Attached<T>, bool),
    sender: &Sender<StreamMessage>,
) -> Result<Option<Submitted<T>>, String> {
    let input = (turn.owner.logical_key.as_str(), turn.cancel.as_deref());
    to.0.admit_child()?;
    T::write(input, to, turn.prompt, sender, None).map_err(SubmissionError::into_legacy)
}

/// What a Pending row's turn hands the owner: the source its attach returned, and the lineage
/// read from that source, which may name a fresh launch after an unplaced Pending was retired.
pub(super) fn pending_handover(
    record: &HostedExecution,
    source: impl FnOnce(&HostedExecution) -> Result<Attached, String>,
) -> Result<(Attached, crate::services::claude_tui::owner_input::Lineage), String> {
    let attached = source(record)?;
    let nonce = attached.nonce.clone();
    let lineage = crate::services::claude_tui::owner_input::Lineage::PendingAttached { nonce };
    Ok((attached, lineage))
}

/// A test's Pending turn handed to the owner hook on this thread: the snapshot `record` the turn
/// read, the execution `attached` its attach returned, and the execution `target` the hook names.
#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn owned_pending_prompt_for_tests(
    turn: &HerdrTurn<'_>,
    (record, attached, target): (&HostedExecution, &HostedExecution, &HostedExecution),
    (session_id, transcript): (&str, PathBuf),
) -> Result<(), String> {
    let hook = crate::services::claude_tui::owner_input::launch_hook().ok_or("no owner hook")?;
    let source = |record: &HostedExecution| -> Result<Attached, String> {
        Ok(Attached {
            nonce: record.execution_nonce.clone(),
            session_id: session_id.into(),
            transcript: transcript.clone(),
            target: gate(record)?,
            bound: true,
            resumed: false,
            awaiting_clear: false,
            physical: physical(record),
            child: None,
        })
    };
    let (_, lineage) = pending_handover(record, |_| source(attached))?;
    let (sender, _receiver) = std::sync::mpsc::channel();
    let to = (source(target)?, false);
    submit_owned(turn, hook, (lineage, None), to, &sender).map(drop)
}

/// The prompt through the owner waiting on this thread: it reserves the frame on the execution
/// the driver observed, binds its pane, and runs this write as its effect; its settlement is final.
pub(super) fn submit_owned<T: Seat>(
    turn: &HerdrTurn<'_>,
    hook: crate::services::claude_tui::owner_input::LaunchHook,
    (lineage, post): (
        crate::services::claude_tui::owner_input::Lineage,
        Option<Arc<HoldNotice>>,
    ),
    (attached, first): (Attached<T>, bool),
    sender: &Sender<StreamMessage>,
) -> Result<Submitted<T>, String> {
    attached.admit_child()?;
    let (socket, pane) = attached
        .physical
        .clone()
        .ok_or("herdr turn: the execution has no pane")?;
    let logical = turn.owner.logical_key.clone();
    let target = serde_json::json!({"host":attached.target.host(),"owner":logical,
        "root":socket,"execution_nonce":attached.nonce});
    let transcript = attached.transcript.display().to_string();
    let source = match std::fs::metadata(&attached.transcript) {
        Ok(meta) if lineage == crate::services::claude_tui::owner_input::Lineage::Existing => {
            serde_json::json!({"kind":"existing","session_id":attached.session_id,
                "transcript":transcript,"file":file_identity(&meta),"offset":meta.len()})
        }
        _ => serde_json::json!({"kind":"pre_source","expected_session_id":attached.session_id,
            "expected_transcript":transcript,"binding_watermark":null}),
    };
    let (cancel, sender) = (turn.cancel.clone(), sender.clone());
    let nonce = attached.nonce.clone();
    let notice = post.map(|post| notice_of(post, &nonce));
    crate::services::claude_tui::owner_input::run_herdr_hook(
        hook,
        lineage,
        target,
        source,
        format!("{socket}#{pane}"),
        clear_epoch::scoped_effect(move |frame: String| {
            guarded_outcome::capture_preparation_value(|| {
                let notice = notice.as_deref();
                let input = (logical.as_str(), cancel.as_deref());
                let written = T::write(input, (attached, first), &frame, &sender, notice)?;
                let submitted = written.ok_or_else(|| {
                    before_payload(&logical, "input cancelled before first key", None)
                })?;
                Ok(submitted)
            })
        }),
    )
}

/// The direct submit, for tests outside this module.
#[cfg(any(test, feature = "test-support"))]
pub fn submit_for_test(
    turn: &HerdrTurn<'_>,
    attached: Attached,
    sender: &Sender<StreamMessage>,
) -> Result<Option<Submitted>, String> {
    submit(turn, (attached, false), sender)
}

/// The owned submit, for tests outside this module.
#[cfg(any(test, feature = "test-support"))]
pub fn submit_owned_for_test(
    turn: &HerdrTurn<'_>,
    hook: crate::services::claude_tui::owner_input::LaunchHook,
    lineage: (
        crate::services::claude_tui::owner_input::Lineage,
        Option<Arc<HoldNotice>>,
    ),
    attached: Attached,
    sender: &Sender<StreamMessage>,
) -> Result<Submitted, String> {
    submit_owned(turn, hook, lineage, (attached, false), sender)
}

/// The gated content write, for tests outside this module.
#[cfg(any(test, feature = "test-support"))]
pub fn write_for_test(
    logical: &str,
    cancel: Option<&CancelToken>,
    attached: Attached,
    prompt: &str,
    sender: &Sender<StreamMessage>,
    notice: Option<&Notice>,
) -> Result<Option<Submitted>, SubmissionError> {
    write(logical, cancel, attached, prompt, sender, notice)
}

/// The v2 hold record a write leaves before its first key, for tests outside this module.
#[cfg(any(test, feature = "test-support"))]
pub fn held_record_for_test(
    logical: &str,
    attached: &Attached,
    prompt: &str,
    before: u64,
    started_at: chrono::DateTime<chrono::Utc>,
) -> hold_record::HoldRecord {
    held_record(logical, attached, prompt, before, started_at)
}

/// The hold's final outcome write, for tests outside this module.
#[cfg(any(test, feature = "test-support"))]
pub fn record_outcome_for_test(record: hold_record::HoldRecord, run: &InputRun) {
    record_outcome(record, run)
}

/// Runs `type_in` as the turn's one input to `attached`, given the transcript's end and the time:
/// in this clear epoch, under the composer lock and the token's stop state. `None` when a stop
/// closed the input first.
pub(crate) fn run_input<T>(
    (logical, cancel): (&str, Option<&CancelToken>),
    attached: Attached<T>,
    sender: &Sender<StreamMessage>,
    type_in: impl FnOnce(&Attached<T>, u64, chrono::DateTime<chrono::Utc>) -> InputRun,
) -> Result<Option<(InputRun, Submitted<T>)>, SubmissionError> {
    let epoch_scope = clear_epoch::current();
    let checked = epoch_scope
        .as_ref()
        .map(|scope| scope.check_epoch())
        .transpose()
        .map_err(|error| before_payload(logical, &error, None))?;
    let path = attached.transcript.as_path();
    let transcript = path.display().to_string();
    let length = || std::fs::metadata(path).map_or(0, |meta| meta.len());
    let session_id = attached.session_id.clone();
    if let Some(token) = cancel {
        token.observe_native_session(&session_id);
    }
    let _ = sender.send(StreamMessage::Init {
        session_id: session_id.clone(),
        raw_session_id: Some(session_id),
    });
    let (before, started_at) = (length(), chrono::Utc::now());
    #[cfg(any(test, feature = "test-support"))]
    before_start::test_input_boundary(cancel);
    let start = || {
        let mut start = HerdrTurnStart::at_end_of(&attached.nonce, path, Some(started_at));
        start.offset = before;
        start
    };
    let mut denied = None;
    let result = observed_input(cancel, start, || {
        crate::services::claude_tui::composer_lock::with_composer_mutation_lock(logical, || {
            let _permit = match checked
                .as_ref()
                .map(|checked| checked.begin_effect())
                .transpose()
            {
                Ok(permit) => permit,
                Err(detail) => {
                    denied = Some(detail);
                    return InputRun::Refused(
                        crate::services::claude_tui::host_input::InputRefusal::Conflict,
                    );
                }
            };
            if let Some(child) = attached.fresh_child()
                && let Err(error) = attached.check_child(child, false)
            {
                denied = Some(error);
                return InputRun::Refused(
                    crate::services::claude_tui::host_input::InputRefusal::Conflict,
                );
            }
            type_in(&attached, before, started_at)
        })
    });
    if let Some(scope) = epoch_scope {
        scope.finish_start();
    }
    if let Some(detail) = denied {
        return Err(before_payload(logical, &detail, None));
    }
    let HerdrInputRun::Ran(run) = result? else {
        return Ok(None);
    };
    let submitted = Submitted {
        attached,
        transcript,
        before,
        started_at,
    };
    Ok(Some((run, submitted)))
}

pub(super) fn write(
    logical: &str,
    cancel: Option<&CancelToken>,
    attached: Attached,
    prompt: &str,
    sender: &Sender<StreamMessage>,
    notice: Option<&Notice>,
) -> Result<Option<Submitted>, SubmissionError> {
    let plan = [
        TuiInputAction::PasteBuffer(prompt.to_owned()),
        TuiInputAction::Enter,
    ];
    let person = crate::services::claude_tui::owner_input::person();
    let (kept, failed) = (std::cell::Cell::new(false), std::cell::RefCell::new(None));
    let seen = std::cell::RefCell::new(None);
    let input = (logical, cancel);
    let ran = run_input(input, attached, sender, |attached, before, started_at| {
        let path = attached.transcript.as_path();
        let record = held_record(logical, attached, prompt, before, started_at);
        let ports = hold_resolve::LivePorts {
            target: &attached.target,
            notice,
        };
        // The earlier hold is judged, this hold recorded, keys sent and the outcome recorded
        // under one lock, so no pass ever reads a hold whose write still runs.
        let pending = match crate::services::claude_tui::owner_input::active() {
            true => !matches!(
                hold_resolve::judge(logical, &attached.nonce, &ports, &mut seen.borrow_mut()),
                Ok(hold_resolve::Verdict::Clear(_))
            ),
            false => input_held(&attached.nonce).unwrap_or(true),
        };
        if pending {
            kept.set(true);
            return InputRun::Refused(
                crate::services::claude_tui::host_input::InputRefusal::Unknown,
            );
        }
        if let Err(error) = hold_resolve::clear_leftover(&attached.nonce, &ports) {
            tracing::warn!(logical, %error, "herdr turn: leftover frame not cleared");
        }
        if let Err(error) = hold_record::write(&record) {
            *failed.borrow_mut() = Some(error);
            return InputRun::Refused(
                crate::services::claude_tui::host_input::InputRefusal::Unknown,
            );
        }
        let clear = attached
            .awaiting_clear
            .then(|| composer::wait_for_clear(logical, &attached.nonce, path, cancel))
            .transpose();
        let run = clear.map_or_else(std::convert::identity, |_| {
            let _ = composer::take_touched();
            let submit = if attached.bound && !attached.awaiting_clear {
                composer::run_followup
            } else {
                composer::run_ready
            };
            submit(person, logical, path, &attached.target, &plan, cancel)
        });
        record_outcome(record.clone(), &run);
        run
    })?;
    let Some((run, submitted)) = ran else {
        return Ok(None);
    };
    let attached = &submitted.attached;
    if kept.get() {
        let (nonce, seen) = (attached.nonce.clone(), seen.into_inner());
        let probe = hold_resolve::watch(nonce, seen);
        crate::services::claude_tui::owner_input::record_preparation_watch(probe);
        return Err(before_payload(logical, "herdr_input_hold_pending", None));
    }
    if let Some(error) = failed.into_inner() {
        return Err(error.into());
    }
    match run {
        InputRun::Applied => {
            crate::logging::intake_timing::mark(crate::logging::intake_timing::Stage::Applied)
        }
        stopped @ (InputRun::Refused(_) | InputRun::Cancelled { confirmed: 0 }) => {
            let pane = attached.target.clone();
            let watched_session = logical.to_owned();
            let clearing = attached.awaiting_clear;
            let bound = attached.bound;
            let epoch = attached.nonce.clone();
            let path = attached.transcript.clone();
            crate::services::claude_tui::owner_input::record_preparation_watch(Box::new(
                move || {
                    held_input_screen(
                        person,
                        &watched_session,
                        &pane,
                        clearing,
                        bound,
                        &epoch,
                        &path,
                    )
                },
            ));
            use crate::services::claude_tui::host_input::InputRefusal;
            let unproven = match stopped {
                InputRun::Refused(InputRefusal::Unproven(end)) => Some(end),
                _ => None,
            };
            let modal = matches!(
                stopped,
                InputRun::Refused(InputRefusal::Waits(
                    crate::services::claude_tui::readiness::WaitCause::Modal
                ))
            );
            let mut detail = format!("Claude composer held before first key: {stopped:?}");
            if modal && let Some(evidence) = composer::take_modal_detail() {
                detail.push(' ');
                detail.push_str(&evidence);
            }
            let mut held = before_payload(logical, &detail, unproven);
            if let SubmissionError::Held(hold) = &mut held {
                hold.modal = modal;
            }
            return Err(held);
        }
        stopped => return Err(SubmissionError::Guarded(stopped)),
    }
    Ok(Some(submitted))
}

/// The v2 hold this write records before its first key: `in_flight`, no proof, no text.
fn held_record(
    logical: &str,
    attached: &Attached,
    prompt: &str,
    before: u64,
    started_at: chrono::DateTime<chrono::Utc>,
) -> hold_record::HoldRecord {
    input_record(
        "claude",
        logical,
        &attached.nonce,
        prompt,
        Some((&attached.transcript, before)),
        started_at,
    )
}

pub(crate) fn notice_of(post: Arc<HoldNotice>, nonce: &str) -> Arc<Notice> {
    let nonce = nonce.to_owned();
    Arc::new(move |hold: &str| post(&nonce, hold))
}

pub(crate) fn input_record(
    provider: &str,
    logical: &str,
    nonce: &str,
    prompt: &str,
    source: Option<(&Path, u64)>,
    started_at: chrono::DateTime<chrono::Utc>,
) -> hold_record::HoldRecord {
    let file = source.and_then(|(path, _)| std::fs::metadata(path).ok());
    hold_record::HoldRecord {
        schema: 2,
        recorded_at: chrono::Utc::now().to_rfc3339(),
        provider: provider.into(),
        logical_key: logical.into(),
        execution_nonce: nonce.into(),
        hold_id: uuid::Uuid::new_v4().simple().to_string(),
        frame_sha256: hold_record::sha256_hex(prompt.as_bytes()),
        screen_exact: hold_record::screen_exact(prompt),
        transcript: source
            .map(|(path, _)| path.display().to_string())
            .unwrap_or_default(),
        file: file.as_ref().map(file_identity),
        offset_before: source.map_or(0, |(_, offset)| offset),
        started_at: started_at.to_rfc3339(),
        send_outcome: hold_record::SendOutcome::InFlight,
        outcome_at: None,
        unsent_proof: hold_record::UnsentProof::None,
        cleanup_phase: hold_record::CleanupPhase::None,
        cleanup_at: None,
        reservation: None,
        unclear_passes: 0,
        notice_intent_at: None,
        notice_enqueued_at: None,
        residue: Vec::new(),
    }
}

/// Ends the hold of an untouched or submitted composer; otherwise rewrites `in_flight` once with
/// the final outcome and entrusts the touched reservation to the hold.
fn record_outcome(mut record: hold_record::HoldRecord, run: &InputRun) {
    let touched = composer::take_touched();
    let Some((outcome, proof)) = hold_record::outcome(run) else {
        if let super::HoldRelease::Kept(error) = super::release_hold(&record.execution_nonce) {
            tracing::warn!(logical = %record.logical_key, %error, "herdr turn: input hold kept");
        }
        return;
    };
    (record.send_outcome, record.unsent_proof) = (outcome, proof);
    record.outcome_at = Some(chrono::Utc::now().to_rfc3339());
    record.reservation = touched.as_ref().map(|r| r.revision());
    if let Some(reservation) = touched {
        hold_resolve::entrust(&record.hold_id, reservation);
    }
    if let Err(error) = hold_record::write(&record) {
        tracing::warn!(logical = %record.logical_key, %error, "herdr turn: outcome not recorded");
    }
}

pub(crate) fn before_payload(
    logical: &str,
    detail: &str,
    unproven: Option<crate::services::claude_tui::readiness::Unproven>,
) -> SubmissionError {
    crate::services::claude_tui::owner_input::vetoed(detail);
    SubmissionError::Held(crate::services::claude_tui::input::PreparationHold {
        target: logical.into(),
        reason: "herdr_composer_not_ready",
        phase: crate::services::claude_tui::input::EffectPhase::BeforePayload,
        detail: detail.into(),
        modal: false,
        unproven,
    })
}

/// Runs `publish` under the pane's source authority unless a termination chose execution `nonce`:
/// the input it already sent stays settled, but nothing more of it is published or bound.
fn publishes(
    logical: &str,
    nonce: &str,
    publish: impl FnOnce(&session_host::TmuxSourceAuthority<'_>),
) -> bool {
    session_host::with_tmux_source_authority(logical, |authority| {
        let live = !session_host::execution_closing(nonce);
        if live {
            publish(authority);
        }
        live
    })
}

#[cfg(any(test, feature = "test-support"))]
pub fn first_model_answer_for_test(
    path: &Path,
    session: &str,
    (start, end, file): (u64, u64, SourceFileIdentity),
) -> Option<serde_json::Value> {
    first_model_answer(path, session, (start, end, file))
}

fn first_model_answer(
    path: &Path,
    session: &str,
    (start, end, expected): (u64, u64, SourceFileIdentity),
) -> Option<serde_json::Value> {
    use std::io::{BufRead, Read, Seek};

    let count = end.checked_sub(start)?;
    if !matches!(expected, SourceFileIdentity::Unix { .. }) {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    if SourceFileIdentity::from_open_file(&file) != expected || file.metadata().ok()?.len() < end {
        return None;
    }
    file.seek(std::io::SeekFrom::Start(start)).ok()?;
    let bytes = file.take(count.min(2 * 1024 * 1024));
    std::io::BufReader::new(bytes)
        .split(b'\n')
        .find_map(|line| {
            let record: serde_json::Value = serde_json::from_slice(&line.ok()?).ok()?;
            (record["type"] == "assistant"
                && record["sessionId"].as_str() == Some(session)
                && record["isSidechain"] != true)
                .then_some(record)
        })
}

pub(super) fn observe<T: Seat>(
    turn: &HerdrTurn<'_>,
    runtime: &Handle,
    submitted: Submitted<T>,
    sender: Sender<StreamMessage>,
    model_seen: Option<impl FnOnce(&str, &serde_json::Value)>,
) -> Result<(), String> {
    use crate::services::claude_tui::{readiness, source_verify};
    use crate::services::tui_prompt_dedupe::{self as dedupe, binding_context};

    let Submitted {
        attached,
        transcript,
        before,
        started_at,
    } = submitted;
    let path = attached.transcript.as_path();
    let length = || std::fs::metadata(path).map_or(0, |meta| meta.len());
    let cancel = turn.cancel.as_deref();
    let start = before;
    let logical = turn.owner.logical_key.as_str();
    let launch_start = if attached.bound {
        None
    } else {
        readiness::launch_start_hook(logical, &attached.nonce, &attached.session_id, path)
    };
    let child = attached.fresh_child().is_some_and(ChildExecution::is_child);
    let transcript_ready = || {
        use source_verify::{FirstRecord, OpenedTranscript};
        if launch_start.is_none() && !child {
            return path.exists();
        }
        // An empty or partial first record cannot verify the launch source yet.
        !matches!(
            source_verify::observe_transcript(path),
            Ok(OpenedTranscript::Missing
                | OpenedTranscript::Opened {
                    first: FirstRecord::NotWritten,
                    ..
                })
        )
    };
    if !transcript_ready() {
        let started = Instant::now();
        let timeout = Duration::from_secs(120);
        let mut interval = Duration::from_millis(10);
        loop {
            if cancel_requested(cancel) {
                return Ok(());
            }
            if transcript_ready() {
                break;
            }
            if started.elapsed() >= timeout {
                tracing::warn!(logical, transcript_path = %transcript, timeout_secs = timeout.as_secs(),
                    "claude_tui transcript file did not appear after prompt submission");
                return Err(format!(
                    "timeout waiting for claude tui transcript file after {}s; capture_available=false; prompt_marker_detected=false",
                    timeout.as_secs()
                ));
            }
            std::thread::sleep(interval);
            interval = Duration::from_millis((interval.as_millis() as u64 * 3 / 2).min(500));
        }
    }
    if child && !first_record(path, &attached.session_id, None) {
        return Err("child transcript identity unverified".into());
    }
    let binding = |last_offset| {
        TuiRuntimeBinding::claude(
            transcript.clone(),
            Some(attached.session_id.clone()),
            last_offset,
        )
    };
    // Resolve and verify the launch source before the first read exposes the busy turn.
    let mut bound = attached.bound;
    if !bound {
        let live = publishes(logical, &attached.nonce, |authority| {
            let published = dedupe::register_launched_tmux_runtime_binding_under_source_authority(
                authority,
                binding(start),
            );
            if let (true, Some(hook)) = (published, launch_start.as_ref())
                && dedupe::herdr_execution_is(logical, &attached.nonce)
                && matches!(binding_context::observe_spawn_nonce_marker(logical),
                    binding_context::SpawnNonceMarker::Known(nonce) if nonce == attached.nonce)
                && let Err(error) =
                    dedupe::reclaim_with_current_prompt(authority, &attached.session_id, hook)
            {
                tracing::warn!(logical, %error, "Claude launch source verification not persisted");
            }
        });
        bound = live
            && runtime.block_on(bind_once_logged(
                turn,
                &attached.nonce,
                attached.child.as_deref(),
            ));
    }
    let (mut terminal, mut unconfirmed) = (None, false);
    let kind = Some(RuntimeHandoffKind::ClaudeTui);
    let probe = host_poll_probe(kind, &transcript);
    let cancel = turn.cancel.clone();
    if let Some(token) = cancel.as_ref()
        && herdr_provider_terminal_only(Some(token)).is_some()
    {
        let gone = || attached.target.gone();
        let ended = |at| terminal_replay::ended_tail(&transcript, at, started_at, gone);
        let read = read_to_provider_terminal(&transcript, start, &sender, token, ended);
        terminal = read?.map(|terminal| (terminal, token.clone()));
        unconfirmed = terminal.is_none();
    } else {
        read_output_file_until_result_with_harvest(
            &transcript,
            start,
            sender.clone(),
            cancel,
            probe,
        )
        .map_err(|failure| failure.error)?;
    }
    // A read the row pass woke after settling the turn elsewhere binds nothing to its execution.
    let woken = turn
        .cancel
        .as_deref()
        .is_some_and(CancelToken::is_completion_cleanup);
    if unconfirmed && woken {
        return Ok(());
    }
    // A Herdr turn hands off exactly where its terminal record ends, never past it.
    let terminal_end = terminal.as_ref().map(|(read, ..)| read.end);
    let handoff_end = || terminal_end.unwrap_or_else(length);
    // Registered again at the handoff offset, before any terminal of this turn reaches admission.
    let live = publishes(logical, &attached.nonce, |authority| {
        let handoff = binding(handoff_end());
        dedupe::register_launched_tmux_runtime_binding_under_source_authority(authority, handoff);
    });
    if live && !bound {
        runtime.block_on(bind_once_logged(
            turn,
            &attached.nonce,
            attached.child.as_deref(),
        ));
    }
    if let Some((read, token)) = terminal.take() {
        if live
            && read.kind.is_completed()
            && read.session_id.as_deref() == Some(attached.session_id.as_str())
            && let Some(model_seen) = model_seen
            && let Some(selector) = turn.model
            && let Some(answer) = first_model_answer(
                path,
                &attached.session_id,
                (
                    read.start,
                    read.end,
                    SourceFileIdentity::Unix {
                        dev: read.file.0,
                        ino: read.file.1,
                    },
                ),
            )
        {
            publishes(logical, &attached.nonce, |_| {
                if dedupe::herdr_execution_is(logical, &attached.nonce) {
                    model_seen(selector, &answer);
                }
            });
        }

        let _ = sender.send(read.frame(&transcript, logical, &token));
    }
    // A read that ended without this turn's terminal hands no runtime to a watcher to finish.
    if unconfirmed {
        return Ok(());
    }
    let _ = sender.send(StreamMessage::RuntimeReady {
        handoff: RuntimeHandoff::ClaudeTui {
            transcript_path: transcript,
            tmux_session_name: logical.to_owned(),
            last_offset: handoff_end(),
            turn_read: None,
        },
    });
    Ok(())
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub(super) fn observe_cold_for_tests(
    turn: &HerdrTurn<'_>,
    attached: Attached,
    sender: Sender<StreamMessage>,
) -> Result<(), String> {
    let submitted = Submitted {
        transcript: attached.transcript.display().to_string(),
        attached,
        before: 0,
        started_at: chrono::Utc::now(),
    };
    observe(
        turn,
        &Handle::current(),
        submitted,
        sender,
        None::<fn(&str, &serde_json::Value)>,
    )
}

pub(crate) fn held_input_screen(
    person: bool,
    session: &str,
    pane: &HerdrTarget,
    clearing: bool,
    bound: bool,
    epoch: &str,
    path: &Path,
) -> crate::services::claude_tui::busy_inject::Screen {
    let _ = crate::services::claude_tui::composer_lock::try_with_composer_mutation_lock(
        session,
        || {
            use crate::services::claude::herdr_stop_restored as restored;
            restored::clear_settled(path, pane);
            let ports = hold_resolve::LivePorts {
                target: pane,
                notice: None,
            };
            let _ = hold_resolve::clear_leftover(epoch, &ports);
        },
    );
    composer::retry_screen(
        person,
        session,
        path,
        clearing.then_some(epoch),
        bound,
        || pane.capture_ansi(-80),
    )
}

#[cfg(test)]
#[test]
fn c132_early_cancel_never_binds_or_announces_runtime() {
    regression_tests::c132_early_cancel_never_binds_or_announces_runtime();
}

#[cfg(any(test, feature = "test-support"))]
pub mod regression_tests {
    use super::*;

    #[cfg(test)]
    pub(super) fn c132_early_cancel_never_binds_or_announces_runtime() {
        use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, KEY, NODE, SESSION};
        let root = tempfile::tempdir().unwrap();
        let root_guard = crate::config::set_agentdesk_root_for_test(root.path());
        let rig = HerdrRig::start();
        let registry_guard = rig.registry_on_this_thread();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let entered = runtime.enter();
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/unused_c132")
            .unwrap();
        for cleanup in [false, true] {
            let logical = format!("c132-{}", uuid::Uuid::new_v4());
            let transcript = root.path().join(format!("{logical}.jsonl"));
            let (owner, attached) = regression_attached(&rig, &logical, &transcript);
            let token = Arc::new(CancelToken::new());
            token
                .cancelled
                .store(true, std::sync::atomic::Ordering::Release);
            if cleanup {
                token.mark_completion_cleanup();
            }
            let turn = HerdrTurn {
                pool: &pool,
                owner,
                channel_id: 1,
                endpoint: HerdrLaunchEndpoint {
                    execution_node: NODE.into(),
                    config_key: KEY.into(),
                    socket_addr: rig.socket().display().to_string(),
                    herdr_session: SESSION.into(),
                },
                row: None,
                prompt: "never sent",
                working_dir: "/tmp",
                session_id: None,
                force_fresh: false,
                system_prompt: None,
                model: None,
                effort: None,
                fast_mode: None,
                hook_endpoint: None,
                cancel: Some(token),
            };
            let submitted = Submitted {
                attached,
                transcript: transcript.display().to_string(),
                before: 17,
                started_at: chrono::Utc::now(),
            };
            let (sender, receiver) = std::sync::mpsc::channel();
            observe(
                &turn,
                &runtime.handle(),
                submitted,
                sender,
                None::<fn(&str, &serde_json::Value)>,
            )
            .unwrap();
            let frames: Vec<_> = receiver.try_iter().collect();
            assert!(
                !frames
                    .iter()
                    .any(|frame| matches!(frame, StreamMessage::RuntimeReady { .. })),
                "early cancellation announced a successful runtime: cleanup={cleanup}"
            );
            assert!(
                crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(&logical)
                    .is_none(),
                "early cancellation registered a runtime: cleanup={cleanup}"
            );
            assert!(!transcript.exists());
        }
        drop(entered);
        drop(registry_guard);
        drop(root_guard);
    }

    pub fn regression_attached(
        rig: &session_host::herdr_socket_rig_tests::HerdrRig,
        logical: &str,
        transcript: &Path,
    ) -> (HostedOwner, Attached) {
        use crate::db::dispatched_sessions::hosted_execution::{
            HostedExecution, HostedLocation, SourceRef,
        };
        use crate::services::session_host::herdr_socket_rig_tests::{KEY, NODE, PANE, SESSION};
        let nonce = "00112233445566778899aabbccddee01";
        let owner = HostedOwner {
            provider: "claude".into(),
            discord_token_hash: "test".into(),
            channel_id: "1".into(),
            logical_key: logical.into(),
            owner_node: NODE.into(),
            runtime_root: "test".into(),
        };
        let record = HostedExecution {
            ownership: Default::default(),
            schema: 1,
            state: HostedState::Bound,
            execution_nonce: nonce.into(),
            owner: owner.clone(),
            location: Some(HostedLocation {
                host: "herdr".into(),
                execution_node: NODE.into(),
                endpoint_config_key: KEY.into(),
                socket_addr: rig.socket().display().to_string(),
                named_session: SESSION.into(),
                pane_id: PANE.into(),
            }),
            expected: Some(rig.expected(nonce)),
            source_ref: SourceRef {
                runtime_root: "test".into(),
                channel: "1".into(),
                provider: "claude".into(),
                logical_key: logical.into(),
                execution_nonce: nonce.into(),
                initial_source: None,
                baseline_event_seq: None,
            },
        };
        crate::services::claude_tui::readiness::test_support::pre_source(logical, transcript);
        (
            owner,
            Attached {
                nonce: nonce.into(),
                session_id: "regression-native".into(),
                transcript: transcript.to_path_buf(),
                target: herdr_endpoints().target(&record).unwrap(),
                bound: true,
                resumed: false,
                awaiting_clear: false,
                physical: None,
                child: None,
            },
        )
    }
}

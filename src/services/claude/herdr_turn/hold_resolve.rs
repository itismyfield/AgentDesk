//! Resolves an earlier input's hold under the composer lock, right before the next first key.
//! Only an exact transcript record after the stored offset proves delivery.
use super::hold_record::{self, Held, HoldRecord, SendOutcome};
use crate::services::claude_tui::busy_inject::Screen;
use crate::services::claude_tui::readiness::Reservation;
use crate::services::claude_tui::source_verify::renumbered_file;
use crate::services::tui_o::shadow::capture::{FileMatch, file_identity};
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const RECEIPT: Duration = Duration::from_secs(15);
const SELF_RETRY: Duration = Duration::from_secs(30);
const IN_FLIGHT_WARN_AFTER: Duration = Duration::from_secs(60);

/// What a resolver pass may touch: execution identity, the gated pane and this hold's notice row.
pub(crate) trait Ports {
    fn confirmed(&self) -> bool;
    fn capture(&self) -> Option<String>;
    /// Gated backspaces, or a single line kill for a complete header longer than the batch.
    fn clear(&self, count: usize) -> Keys;
    fn notice(&self, hold_id: &str) -> Result<i64, String>;
}

/// The execution gate, its pane and the retention notice available to a resolver pass.
pub(crate) struct LivePorts<'a> {
    pub(crate) target: &'a crate::services::session_host::HerdrTarget,
    pub(crate) notice: Option<&'a super::first_input::Notice>,
}

impl Ports for LivePorts<'_> {
    fn confirmed(&self) -> bool {
        self.target.execution_confirmed()
    }
    fn capture(&self) -> Option<String> {
        self.target.capture_ansi(-80)
    }
    fn clear(&self, count: usize) -> Keys {
        use crate::services::claude_tui::input::TuiInputAction;
        let plan = [if count > CLEAR_BATCH {
            TuiInputAction::CtrlU
        } else {
            TuiInputAction::Backspace(count)
        }];
        match crate::services::claude_tui::host_input::run_herdr(self.target, &plan, None) {
            super::InputRun::Applied => Keys::Applied,
            run if run.unsent() => Keys::Refused,
            _ => Keys::Unknown,
        }
    }
    fn notice(&self, hold: &str) -> Result<i64, String> {
        self.notice.ok_or("herdr turn: no hold notice outbox")?(hold)
    }
}

/// How a key batch ended: every key applied, none sent, or sent with no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Keys {
    Applied,
    Refused,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Disposition {
    Delivered,
    Undelivered,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// No hold is left; `Some` names how this pass released one.
    Clear(Option<Disposition>),
    Kept,
}

#[derive(Default)]
struct Memory {
    /// Reservations touched writes left, by hold; only this process can settle them.
    entrusted: HashMap<String, Reservation>,
    /// Unlinked holds whose directory sync failed, by execution.
    unsynced: HashMap<String, ()>,
    /// Long in-flight holds already logged by this process, by hold ID.
    warned_in_flight: HashSet<String>,
}
static MEMORY: LazyLock<Mutex<Memory>> = LazyLock::new(Mutex::default);
fn memory() -> MutexGuard<'static, Memory> {
    MEMORY.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn entrust(hold_id: &str, reservation: Reservation) {
    memory().entrusted.insert(hold_id.to_owned(), reservation);
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

fn since(at: &str) -> Duration {
    chrono::DateTime::parse_from_rfc3339(at)
        .ok()
        .and_then(|at| {
            (chrono::Utc::now() - at.with_timezone(&chrono::Utc))
                .to_std()
                .ok()
        })
        .unwrap_or(Duration::ZERO)
}

fn receipt_elapsed(record: &HoldRecord) -> bool {
    since(record.outcome_at.as_ref().unwrap_or(&record.recorded_at)) >= RECEIPT
}

pub(crate) fn before_start(
    owner: &super::HostedOwner,
    record: &super::HostedExecution,
) -> Result<(), String> {
    let nonce = &record.execution_nonce;
    if !super::input_held(nonce)? {
        return Ok(());
    }
    if record.owner != *owner {
        return Err("herdr turn: held execution owner changed".into());
    }
    let logical = &owner.logical_key;
    let check = || {
        let ports = LivePorts {
            target: &super::gate(record)?,
            notice: None,
        };
        match resolve(logical, nonce, &ports)? {
            Verdict::Clear(_) => Ok(()),
            Verdict::Kept => super::not_held(nonce),
        }
    };
    match owner.provider.as_str() {
        "codex" => crate::services::codex_tui::input::with_composer_mutation_lock(logical, check),
        "claude" => {
            crate::services::claude_tui::composer_lock::with_composer_mutation_lock(logical, check)
        }
        _ => super::not_held(nonce),
    }
}

/// One pass over execution `nonce`'s hold; the caller holds the composer lock.
pub(crate) fn resolve(logical: &str, nonce: &str, ports: &dyn Ports) -> Result<Verdict, String> {
    judge(logical, nonce, ports, &mut None)
}

/// [`resolve`], leaving in `seen` the evidence the pass decided on for the held front's watch.
pub(crate) fn judge(
    logical: &str,
    nonce: &str,
    ports: &dyn Ports,
    seen: &mut Option<Basis>,
) -> Result<Verdict, String> {
    if memory().unsynced.contains_key(nonce) {
        hold_record::ensure_absent_durable(nonce).map_err(|error| {
            tracing::warn!(logical, %error, "herdr turn: released hold not yet durable");
            error
        })?;
        memory().unsynced.remove(nonce);
    }
    let Some(held) = hold_record::read(nonce)? else {
        return Ok(Verdict::Clear(None));
    };
    *seen = Some(basis_of(&held));
    if !ports.confirmed() {
        return Ok(Verdict::Kept);
    }
    let mut record = match held {
        Held::V1 {
            hold_id,
            recorded_at,
        } => {
            if !recorded_at.is_empty() && since(&recorded_at) < RECEIPT {
                return Ok(Verdict::Kept);
            }
            return match ports.notice(&hold_id) {
                Ok(_) => unlink(nonce, Disposition::Undelivered),
                Err(_) => Ok(Verdict::Kept),
            };
        }
        Held::V2(record) if record.logical_key == logical => *record,
        Held::V2(_) => return Ok(Verdict::Kept),
    };
    warn_in_flight(&record);
    if delivered(&record) {
        return release(record, Disposition::Delivered);
    }
    if record.provider == "codex"
        || !receipt_elapsed(&record)
        || !secure_notice(&mut record, ports)?
    {
        return Ok(Verdict::Kept);
    }
    // Clearing is best effort: a frame still shown never keeps the hold. Its evidence outlives
    // the hold so the next input or its watch clears it.
    if !own_frame_gone(&mut record, ports, hold_record::write)? {
        tracing::warn!(
            logical,
            nonce,
            "herdr turn: held frame left on screen at release"
        );
        if let Err(error) = hold_record::write_leftover(&record) {
            tracing::warn!(logical, nonce, %error, "herdr turn: leftover frame not recorded");
        }
    }
    release(record, Disposition::Undelivered)
}

/// Logs a long in-flight hold once per process.
fn warn_in_flight(record: &HoldRecord) {
    if let Some(age) = long_in_flight_age(record)
        && memory().warned_in_flight.insert(record.hold_id.clone())
    {
        tracing::warn!(
            logical = %record.logical_key,
            nonce = %record.execution_nonce,
            hold_id = %record.hold_id,
            age_secs = age.as_secs(),
            "herdr turn: input hold still in flight"
        );
    }
}

/// Every hold on disk is checked for the in-flight warning, with no input needed to run a pass.
pub(crate) fn warn_long_in_flight() {
    let Ok(holds) = super::input_holds() else {
        return;
    };
    for (nonce, _) in holds {
        if let Ok(Some(Held::V2(record))) = hold_record::read(&nonce) {
            warn_scanned(&record);
        }
    }
}

/// A scanned record may be released before its warning; under the composer lock the hold is read
/// again, so a pass that warns and releases in between leaves nothing to warn twice.
fn warn_scanned(scanned: &HoldRecord) {
    if long_in_flight_age(scanned).is_none() {
        return;
    }
    let lock = crate::services::claude_tui::composer_lock::with_composer_mutation_lock;
    lock(&scanned.logical_key, || {
        if let Ok(Some(Held::V2(current))) = hold_record::read(&scanned.execution_nonce)
            && current.hold_id == scanned.hold_id
        {
            warn_in_flight(&current);
        }
    });
}

/// Backspaces per key batch; each batch is one pane write.
const CLEAR_BATCH: usize = 32;

/// Only a prefix with a complete user header can survive as ownership evidence.
fn framed_header_len(text: &str) -> Option<usize> {
    text.lines()
        .next()
        .and_then(|row| row.strip_prefix("[User: "))
        .and_then(|header| header.split_once(']'))
        .filter(|(name, _)| !name.trim().is_empty())
        .map(|(name, _)| "[User: ]".chars().count() + name.chars().count())
}

/// Clears what a released hold left of its own frame; gone, foreign or unread ends the record.
pub(crate) fn clear_leftover(nonce: &str, ports: &dyn Ports) -> Result<(), String> {
    let Some(mut record) = hold_record::read_leftover(nonce)? else {
        return Ok(());
    };
    if ports.confirmed() && own_frame_gone(&mut record, ports, hold_record::write_leftover)? {
        hold_record::remove_leftover(nonce)?;
    }
    Ok(())
}

/// Clears an expired frame in batches, checking the exact body before each write.
fn own_frame_gone(
    record: &mut HoldRecord,
    ports: &dyn Ports,
    save: fn(&HoldRecord) -> Result<std::path::PathBuf, String>,
) -> Result<bool, String> {
    use crate::services::claude_tui::busy_inject::{ModalScan, interrupt_footer, typed_body};
    if !record.screen_exact {
        return Ok(true);
    }
    // The screen drops trailing blanks, so a prefix is compared and recorded without them.
    let digest = |text: &str| hold_record::sha256_hex(text.trim_end().as_bytes());
    let ours = |seen: &str, record: &HoldRecord| {
        let hash = digest(seen);
        (hash == record.frame_sha256).then_some(None).or_else(|| {
            if framed_header_len(seen).is_none() {
                return None;
            }
            record
                .residue
                .iter()
                .find(|(left, _)| *left == hash)
                .map(|(_, chars)| Some(*chars))
        })
    };
    // A modal or busy footer suppresses cleanup keys; expiry still releases the hold.
    let read = || {
        let capture = ports.capture()?;
        if ModalScan::Clear.blocked(&capture) || interrupt_footer(&capture) {
            return None;
        }
        typed_body(&capture)
    };
    let Some(seen) = read() else {
        return Ok(true);
    };
    let Some(left) = ours(&seen, record) else {
        return Ok(true);
    };
    // Blanks the screen cannot show stand in for what applied keys left past the visible text.
    let shown = seen.chars().count();
    let mut text = seen + &" ".repeat(left.unwrap_or(shown).saturating_sub(shown));
    loop {
        let count = text.chars().count();
        let batch = match framed_header_len(&text) {
            Some(header) if count > CLEAR_BATCH && count > header => {
                CLEAR_BATCH.min(count - header)
            }
            Some(header) if count == header => count,
            _ => count.min(CLEAR_BATCH),
        };
        let next: String = text.chars().take(count - batch).collect();
        // A crash at the write can recover a framed prefix; a short fragment stays local.
        let part = (digest(&next), count - batch);
        let added = framed_header_len(&next).is_some() && !record.residue.contains(&part);
        if added {
            record.residue.push(part.clone());
            save(record)?;
        }
        let keys = ports.clear(batch);
        if keys == Keys::Refused {
            if added {
                record.residue.retain(|kept| *kept != part);
                save(record)?;
            }
            return Ok(false);
        }
        text = next;
        if keys == Keys::Unknown {
            return Ok(false);
        }
        match read() {
            Some(seen) if !text.trim_end().is_empty() && seen.trim_end() == text.trim_end() => {}
            seen => {
                let shown = seen.is_some_and(|seen| ours(&seen, record).is_some());
                return Ok(!shown);
            }
        }
    }
}

/// Intent, enqueue under the hold's key, then the durable row record.
fn secure_notice(record: &mut HoldRecord, ports: &dyn Ports) -> Result<bool, String> {
    if record.notice_enqueued_at.is_some() {
        return Ok(true);
    }
    if record.notice_intent_at.is_none() {
        record.notice_intent_at = Some(now());
        hold_record::write(record)?;
    }
    if let Err(error) = ports.notice(&record.hold_id) {
        tracing::warn!(nonce = %record.execution_nonce, %error, "herdr turn: hold notice not enqueued");
        return Ok(false);
    }
    record.notice_enqueued_at = Some(now());
    hold_record::write(record)?;
    Ok(true)
}

/// The release unit: settle this input's own reservation, then unlink durably.
fn release(record: HoldRecord, disposition: Disposition) -> Result<Verdict, String> {
    let entrusted = memory().entrusted.remove(&record.hold_id);
    // A delivered turn's terminal settles its reservation; any other release settles it here.
    if let Some(reservation) = entrusted.filter(|_| disposition != Disposition::Delivered) {
        reservation.not_sent();
    }
    let verdict = unlink(&record.execution_nonce, disposition)?;
    let mut memory = memory();
    memory.warned_in_flight.remove(&record.hold_id);
    Ok(verdict)
}

fn unlink(nonce: &str, disposition: Disposition) -> Result<Verdict, String> {
    tracing::info!(%nonce, ?disposition, "herdr turn: input hold released");
    match super::release_hold(nonce) {
        super::HoldRelease::Released => Ok(Verdict::Clear(Some(disposition))),
        super::HoldRelease::Kept(error) => Err(error),
        super::HoldRelease::NotDurable(error) => {
            memory().unsynced.insert(nonce.to_owned(), ());
            match hold_record::ensure_absent_durable(nonce) {
                Ok(()) => {
                    memory().unsynced.remove(nonce);
                    Ok(Verdict::Clear(Some(disposition)))
                }
                Err(_) => Err(error),
            }
        }
    }
}

/// A user record after the hold's offset in the same file whose body is the frame.
fn delivered(record: &HoldRecord) -> bool {
    use std::io::{BufRead, Seek};
    let mut offset = record.offset_before;
    let mut path = std::path::PathBuf::from(&record.transcript);
    let mut identity = record.file;
    if record.provider == "codex" {
        let Some((source, start)) = crate::services::codex::herdr_turn::hold_source(record) else {
            return false;
        };
        if !path.as_os_str().is_empty()
            && (path != source.path || identity != Some((source.dev, source.ino)))
        {
            return false;
        }
        path = source.path;
        identity = Some((source.dev, source.ino));
        offset = offset.max(start);
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    let current = file_identity(&meta);
    let file_matches = identity.is_none_or(|saved| {
        FileMatch::between(saved, current) == FileMatch::Exact
            || renumbered_file(
                saved,
                chrono::DateTime::parse_from_rfc3339(&record.recorded_at)
                    .ok()
                    .map(|at| at.to_utc()),
                current,
            )
    });
    if !file_matches || meta.len() < offset || file.seek(std::io::SeekFrom::Start(offset)).is_err()
    {
        return false;
    }
    let lines = std::io::BufReader::new(file).lines().map_while(Result::ok);
    if record.provider == "codex" {
        return lines
            .filter_map(|line| serde_json::from_str(&line).ok())
            .filter_map(|row| crate::services::codex_tui::busy_inject::user_input(&row))
            .any(|(body, _)| hold_record::sha256_hex(body.as_bytes()) == record.frame_sha256);
    }
    lines
        .filter(|line| super::is_turn_prompt(line))
        .any(|line| {
            prompt_bodies(&line)
                .any(|body| hold_record::sha256_hex(body.as_bytes()) == record.frame_sha256)
        })
}

fn prompt_bodies(line: &str) -> impl Iterator<Item = String> {
    let json: serde_json::Value = serde_json::from_str(line).unwrap_or_default();
    let bodies = match json.pointer("/message/content") {
        Some(serde_json::Value::String(text)) => vec![text.clone()],
        Some(serde_json::Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|block| block.get("text")?.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    };
    bodies.into_iter()
}

/// Evidence that can change the next resolver pass.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Basis {
    transcript: Option<u64>,
    receipt_elapsed: bool,
    long_in_flight: bool,
}

fn basis_of(held: &Held) -> Basis {
    match held {
        Held::V2(record) => Basis {
            transcript: std::fs::metadata(&record.transcript).ok().map(|m| m.len()),
            receipt_elapsed: receipt_elapsed(record),
            long_in_flight: long_in_flight_age(record).is_some(),
        },
        Held::V1 { recorded_at, .. } => Basis {
            transcript: None,
            receipt_elapsed: recorded_at.is_empty() || since(recorded_at) >= RECEIPT,
            long_in_flight: false,
        },
    }
}

fn long_in_flight_age(record: &HoldRecord) -> Option<Duration> {
    if record.send_outcome != SendOutcome::InFlight {
        return None;
    }
    let age = since(&record.recorded_at);
    (age >= IN_FLIGHT_WARN_AFTER).then_some(age)
}

/// Recheck when transcript evidence or a deadline changes, or when a retry comes due.
pub(crate) fn watch(
    nonce: String,
    seen: Option<Basis>,
) -> crate::services::claude_tui::owner_input::PreparationWatch {
    let (mut ready, armed) = (false, Instant::now());
    Box::new(move || {
        if !ready {
            let current = hold_record::read(&nonce)
                .ok()
                .flatten()
                .as_ref()
                .map(basis_of);
            ready = current.is_none() || current != seen || armed.elapsed() >= SELF_RETRY;
        }
        match ready {
            true => Screen::Ready,
            false => Screen::Unknown,
        }
    })
}

/// After a busy injection's receipt, one pass over the hold of the execution it wrote to.
pub(crate) fn after_busy(logical: &str, nonce: &str, ports: &dyn Ports) {
    if !matches!(hold_record::read(nonce), Ok(Some(_))) {
        return;
    }
    let lock = crate::services::claude_tui::composer_lock::with_composer_mutation_lock;
    let verdict = lock(logical, || resolve(logical, nonce, ports));
    tracing::info!(logical, ?verdict, "herdr turn: hold pass after busy input");
}

#[cfg(test)]
#[path = "hold_resolve_tests.rs"]
mod tests;

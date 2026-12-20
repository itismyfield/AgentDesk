//! One `intake_stage` line per intake waypoint of a Discord message, timed from its snowflake
//! creation; stage gaps come from subtracting lines that share a `msg_id`.

use std::fmt::Write as _;
use std::future::Future;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::services::tui_input::input_key::is_discord_key;

const DISCORD_EPOCH_MS: u64 = 1_420_070_400_000;

/// A line captured while a lock may be held: message, stage, capture time in ms, wait in ms.
struct Line<'a> {
    message: u64,
    stage: &'a str,
    at_ms: u64,
    wait_ms: Option<u64>,
    held_ms: Option<u64>,
    result: Option<&'static str>,
    fields: Option<&'a str>,
    reaction: Option<Reaction>,
}

impl<'a> Line<'a> {
    fn new(message: u64, stage: &'a str, wait_ms: Option<u64>) -> Self {
        Self {
            message,
            stage,
            at_ms: now_ms(),
            wait_ms,
            held_ms: None,
            result: None,
            fields: None,
            reaction: None,
        }
    }
}

pub struct Reaction {
    pub channel: u64,
    pub target_channel: u64,
    pub emoji: char,
    pub result: &'static str,
}

tokio::task_local! {
    /// The gateway message whose event handler runs on this task, for waypoints that see no id.
    static GATEWAY_MESSAGE: Option<u64>;
    /// A queued item's representative id and the source ids merged into it.
    static MERGED: (u64, Arc<[u64]>);
    /// Lines [`defer`] captured for the enclosing [`after`] to write.
    static DEFERRED: Arc<Mutex<Vec<Line<'static>>>>;
}

/// Milliseconds from `message`'s snowflake creation to `now_ms`; a clock behind creation reads 0.
fn since_created_ms(message: u64, now_ms: u64) -> u64 {
    now_ms.saturating_sub((message >> 22) + DISCORD_EPOCH_MS)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// `merged` names the queued representative and the message the stage acted on.
fn write_line(message: u64, note: &Line<'_>, merged: Option<(u64, u64)>) {
    let since = since_created_ms(message, note.at_ms);
    let stage = note.stage;
    let mut line = format!("intake_stage msg_id={message} stage={stage} since_created_ms={since}");
    if let Some(wait) = note.wait_ms {
        let _ = write!(line, " wait_ms={wait}");
    }
    if let Some(held) = note.held_ms {
        let _ = write!(line, " held_ms={held}");
    }
    if let Some(result) = note.result {
        let _ = write!(line, " result={result}");
    }
    if let Some(fields) = note.fields {
        let _ = write!(line, " {fields}");
    }
    if let Some(Reaction {
        channel,
        target_channel,
        emoji,
        result,
    }) = &note.reaction
    {
        let _ = write!(
            line,
            " channel_id={channel} target_channel_id={target_channel} emoji={emoji} result={result}"
        );
    }
    if let Some((rep, target)) = merged {
        let _ = write!(line, " rep_id={rep} target_id={target}");
    }
    tracing::info!("{line}");
}

fn emit(note: Line<'_>) {
    let message = note.message;
    if !is_discord_key(message) {
        return;
    }
    write_line(message, &note, None);
    if note.reaction.is_some() {
        return;
    }
    let _ = MERGED.try_with(|(rep, sources)| {
        if *rep != message {
            return;
        }
        for &source in sources.iter() {
            if source != message && is_discord_key(source) {
                write_line(source, &note, Some((*rep, message)));
            }
        }
    });
}

pub fn mark(message: u64, stage: &str, wait_ms: Option<u64>) {
    emit(Line::new(message, stage, wait_ms));
}

pub struct Span {
    message: Option<u64>,
    stage: &'static str,
    started: Instant,
}

impl Span {
    pub fn start(message: u64, stage: &'static str) -> Self {
        Self::since(message, stage, Instant::now())
    }

    pub fn since(message: u64, stage: &'static str, started: Instant) -> Self {
        Self {
            message: Some(message),
            stage,
            started,
        }
    }

    pub fn current(stage: &'static str) -> Self {
        let message = GATEWAY_MESSAGE.try_with(|m| *m).ok().flatten();
        Self {
            message,
            stage,
            started: Instant::now(),
        }
    }

    fn line<'a>(self, result: &'static str, fields: Option<&'a str>) -> Option<Line<'a>> {
        let mut line = Line::new(
            self.message?,
            self.stage,
            Some(self.started.elapsed().as_millis() as u64),
        );
        line.result = Some(result);
        line.fields = fields;
        Some(line)
    }

    pub fn finish(self, result: &'static str) {
        self.finish_with_fields(result, None);
    }

    pub fn finish_with_fields(self, result: &'static str, fields: Option<&str>) {
        if let Some(line) = self.line(result, fields) {
            emit(line);
        }
    }

    pub fn defer(self, result: &'static str) {
        if let Some(line) = self.line(result, None) {
            defer_line(line);
        }
    }

    pub fn capture_exact(self, result: &'static str) -> impl FnOnce() {
        let line = self.line(result, None);
        move || {
            if let Some(line) = line.filter(|line| is_discord_key(line.message)) {
                write_line(line.message, &line, None);
            }
        }
    }
}

/// Marks the gateway message running on this task, if any.
pub fn mark_current(stage: &str) {
    if let Some(message) = GATEWAY_MESSAGE.try_with(|m| *m).ok().flatten() {
        mark(message, stage, None);
    }
}

/// Marks the user message of a `discord:<channel>:<message>` turn id.
pub fn mark_turn(turn_id: &str, stage: &str) {
    let message = turn_id
        .strip_prefix("discord:")
        .and_then(|rest| rest.rsplit_once(':'))
        .and_then(|(_, message)| message.parse().ok());
    if let Some(message) = message {
        mark(message, stage, None);
    }
}

/// Runs a gateway event handler with `message` visible to [`mark_current`] and [`lock_wait`].
pub fn gateway<F: Future>(message: Option<u64>, handler: F) -> impl Future<Output = F::Output> {
    if let Some(message) = message {
        mark(message, "gateway", None);
    }
    GATEWAY_MESSAGE.scope(message, handler)
}

/// Runs a queued item's handling with its merged source ids, so each source gets the
/// representative's lines.
pub fn merged<F: Future>(
    representative: u64,
    sources: Vec<u64>,
    run: F,
) -> impl Future<Output = F::Output> {
    MERGED.scope((representative, sources.into()), run)
}

/// Captures a line for the enclosing [`after`]; outside one it is dropped rather than written
/// where a lock may be held.
pub fn defer(message: u64, stage: &'static str, wait_ms: Option<u64>) {
    defer_line(Line::new(message, stage, wait_ms));
}

fn defer_line(line: Line<'static>) {
    let _ = DEFERRED.try_with(|lines| lines.lock().unwrap_or_else(|e| e.into_inner()).push(line));
}

pub fn defer_reaction(message: u64, stage: &'static str, wait_ms: Option<u64>, reaction: Reaction) {
    let mut line = Line::new(message, stage, wait_ms);
    line.reaction = Some(reaction);
    defer_line(line);
}

/// Runs `locked`, which may hold locks, and writes the lines it deferred once it returns.
pub fn after<F: Future>(locked: F) -> impl Future<Output = F::Output> {
    after_if(true, locked)
}

pub fn after_if<F: Future>(observe: bool, locked: F) -> impl Future<Output = F::Output> {
    let locked = Box::pin(locked);
    async move {
        if !observe {
            return locked.await;
        }
        let lines = Arc::new(Mutex::new(Vec::new()));
        let output = DEFERRED.scope(lines.clone(), locked).await;
        let lines = std::mem::take(&mut *lines.lock().unwrap_or_else(|e| e.into_inner()));
        lines.into_iter().for_each(emit);
        output
    }
}

/// A lock guard that logs its acquisition wait after release, so the line never lengthens a hold.
pub struct Waited<G> {
    guard: Option<G>,
    line: Option<(Line<'static>, Instant)>,
}

impl<G> Deref for Waited<G> {
    type Target = G;
    fn deref(&self) -> &G {
        self.guard.as_ref().expect("guard is held until drop")
    }
}

impl<G> DerefMut for Waited<G> {
    fn deref_mut(&mut self) -> &mut G {
        self.guard.as_mut().expect("guard is held until drop")
    }
}

impl<G> Drop for Waited<G> {
    fn drop(&mut self) {
        drop(self.guard.take());
        if let Some((mut line, acquired)) = self.line.take() {
            line.held_ms = Some(acquired.elapsed().as_millis() as u64);
            emit(line);
        }
    }
}

/// Awaits `acquire`; under a gateway message the wait is logged as `stage` once the guard drops.
pub async fn lock_wait<F: Future>(stage: &'static str, acquire: F) -> Waited<F::Output> {
    let message = GATEWAY_MESSAGE.try_with(|m| *m).ok().flatten();
    lock_wait_for_message(message, stage, acquire).await
}

pub async fn lock_wait_for<F: Future>(
    message: u64,
    stage: &'static str,
    acquire: F,
) -> Waited<F::Output> {
    lock_wait_for_message(Some(message), stage, acquire).await
}

async fn lock_wait_for_message<F: Future>(
    message: Option<u64>,
    stage: &'static str,
    acquire: F,
) -> Waited<F::Output> {
    let started = Instant::now();
    let guard = acquire.await;
    let acquired = Instant::now();
    let line = message.map(|m| {
        (
            Line::new(
                m,
                stage,
                Some(acquired.duration_since(started).as_millis() as u64),
            ),
            acquired,
        )
    });
    Waited {
        guard: Some(guard),
        line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intake_stage_future_keeps_the_effect_out_of_its_inline_frame() {
        for observe in [false, true] {
            let payload = [0_u8; 32 * 1024];
            let effect = async move {
                std::future::ready(()).await;
                let _ = std::hint::black_box(&payload);
            };
            assert!(std::mem::size_of_val(&effect) >= payload.len());
            let future = after_if(observe, effect);
            let bytes = std::mem::size_of_val(&future);
            assert!(
                bytes <= 256,
                "deferred intake frame: {bytes} bytes (observe={observe})"
            );
        }
    }

    #[test]
    fn since_created_counts_from_snowflake_and_floors_future_at_zero() {
        let created = 1_764_029_880_123;
        let message = ((created - DISCORD_EPOCH_MS) << 22) | 0x3f_ffff;
        assert_eq!(since_created_ms(message, created), 0);
        assert_eq!(since_created_ms(message, created + 7_400), 7_400);
        assert_eq!(since_created_ms(message, created - 1), 0);
    }
}

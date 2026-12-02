use super::*;
use crate::services::discord::host_liveness;
use crate::services::discord::inflight::{InflightTurnState, KeyedTeardown};
use crate::services::provider::session_probe::SessionLiveness;
use crate::services::session_host::HostPresence;

#[cfg(unix)]
fn observe_liveness(name: &str, row: Option<&InflightTurnState>) -> SessionLiveness {
    host_liveness::observe_liveness(name, row)
}

#[cfg(unix)]
fn observe_presence(name: &str, row: Option<&InflightTurnState>) -> Option<HostPresence> {
    host_liveness::observe_presence(name, row)
}

// No tmux off Unix, as before: every session reads absent.
#[cfg(not(unix))]
fn observe_liveness(_name: &str, _row: Option<&InflightTurnState>) -> SessionLiveness {
    SessionLiveness::Missing
}

#[cfg(not(unix))]
fn observe_presence(_name: &str, _row: Option<&InflightTurnState>) -> Option<HostPresence> {
    Some(HostPresence::Missing)
}

/// Retry-aware pane liveness for recovery after dcserver restart; the first check can
/// false-negative while tmux initializes. Another host is neither probed nor retried.
pub(super) fn observe_liveness_with_retry(name: &str) -> SessionLiveness {
    liveness_with_retry(name, None)
}

fn liveness_with_retry(name: &str, row: Option<&InflightTurnState>) -> SessionLiveness {
    let mut liveness = observe_liveness(name, row);
    #[cfg(any(test, feature = "test-support"))]
    reader_trace::observed(name, liveness);
    for attempt in 1..=2u32 {
        if matches!(liveness, SessionLiveness::Alive | SessionLiveness::Unknown) {
            break;
        }
        std::thread::sleep(recovery_retry_backoff(attempt));
        liveness = observe_liveness(name, row);
        #[cfg(any(test, feature = "test-support"))]
        reader_trace::observed(name, liveness);
        if liveness == SessionLiveness::Alive {
            tracing::info!(
                "  [recovery] tmux pane alive on retry {} for {}",
                attempt,
                name
            );
        }
    }
    liveness
}

fn presence_with_retry(name: &str, row: Option<&InflightTurnState>) -> Option<HostPresence> {
    let mut presence = observe_presence(name, row);
    for attempt in 1..=2u32 {
        if matches!(presence, None | Some(HostPresence::Present)) {
            break;
        }
        std::thread::sleep(recovery_retry_backoff(attempt));
        presence = observe_presence(name, row);
        if presence == Some(HostPresence::Present) {
            tracing::info!(
                "  [recovery] tmux session found on retry {} for {}",
                attempt,
                name
            );
        }
    }
    presence
}

/// What restart recovery may do with a row's session. For a Claude row only a local tmux
/// answer moves it; another host, a failed probe or a kept death leaves row and report as stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RestartProbe {
    Alive,
    Missing,
    Defer,
}

impl RestartProbe {
    /// `Some(alive)` to act on, `None` to leave the row for a later pass.
    pub(super) fn alive(self) -> Option<bool> {
        match self {
            Self::Alive => Some(true),
            Self::Missing => Some(false),
            Self::Defer => None,
        }
    }

    fn of_liveness(liveness: SessionLiveness) -> Self {
        match liveness {
            SessionLiveness::Alive => Self::Alive,
            SessionLiveness::Missing => Self::Missing,
            SessionLiveness::Unknown | SessionLiveness::ProbeFailed => Self::Defer,
        }
    }

    fn of_presence(presence: Option<HostPresence>) -> Self {
        match presence {
            Some(HostPresence::Present) => Self::Alive,
            Some(HostPresence::Missing) => Self::Missing,
            Some(HostPresence::ProbeFailed) | None => Self::Defer,
        }
    }

    /// Codex and Qwen keep the name-only probe that reads anything but a death as alive.
    fn legacy(self) -> Self {
        if self == Self::Defer {
            Self::Alive
        } else {
            self
        }
    }
}

/// Claude rows, and Codex rows whose marker names another host than tmux while Codex turns may
/// run on Herdr, read a deferred probe as deferred.
fn typed(provider: &ProviderKind, name: &str) -> bool {
    match provider {
        ProviderKind::Claude => true,
        ProviderKind::Codex => {
            crate::services::turn_host::herdr_turn_switched_on_for(provider)
                && !host_liveness::local_tmux(name, None)
        }
        _ => false,
    }
}

/// The row's pane, retried while tmux settles, with no host-guard read.
fn restart_pane_local(
    provider: &ProviderKind,
    name: &str,
    row: &InflightTurnState,
) -> RestartProbe {
    pane_probe(!typed(provider, name), name, row)
}

/// [`restart_pane_local`] once the caller has read the provider switch.
fn pane_probe(legacy: bool, name: &str, row: &InflightTurnState) -> RestartProbe {
    if legacy {
        return RestartProbe::of_liveness(liveness_with_retry(name, None)).legacy();
    }
    RestartProbe::of_liveness(liveness_with_retry(name, Some(row)))
}

/// The retries sleep up to 2s between tmux calls, so async callers run them on the
/// blocking pool instead of a runtime worker. A panicked probe defers.
async fn probe_off_worker(probe: impl FnOnce() -> RestartProbe + Send + 'static) -> RestartProbe {
    tokio::task::spawn_blocking(probe)
        .await
        .unwrap_or(RestartProbe::Defer)
}

/// The row's pane for a restart decision; a death goes on only when the host guard admits it.
pub(super) async fn restart_pane(
    shared: &SharedData,
    provider: &ProviderKind,
    row: &InflightTurnState,
    name: Option<&str>,
) -> RestartProbe {
    let Some(name) = name else {
        return RestartProbe::Missing;
    };
    // The provider switch is read here: tests force it per thread.
    let legacy = !typed(provider, name);
    let (owned_name, owned_row) = (name.to_string(), row.clone());
    let probe = probe_off_worker(move || pane_probe(legacy, &owned_name, &owned_row)).await;
    admit_death(shared, provider, row, name, probe, "restore_inflight_pane").await
}

/// The row's session presence for a restart decision, guarded as [`restart_pane`] is.
pub(super) async fn restart_session(
    shared: &SharedData,
    provider: &ProviderKind,
    row: &InflightTurnState,
    name: Option<&str>,
) -> RestartProbe {
    let Some(name) = name else {
        return RestartProbe::Missing;
    };
    // The provider switch is read here: tests force it per thread.
    let legacy = !typed(provider, name);
    let (owned_name, owned_row) = (name.to_string(), row.clone());
    let probe = probe_off_worker(move || {
        let row = (!legacy).then_some(&owned_row);
        RestartProbe::of_presence(presence_with_retry(&owned_name, row))
    })
    .await;
    if legacy {
        return probe.legacy();
    }
    admit_death(
        shared,
        provider,
        row,
        name,
        probe,
        "restore_inflight_session",
    )
    .await
}

async fn admit_death(
    shared: &SharedData,
    provider: &ProviderKind,
    row: &InflightTurnState,
    name: &str,
    probe: RestartProbe,
    caller: &str,
) -> RestartProbe {
    let verdict = match probe {
        RestartProbe::Missing if typed(provider, name) => {
            let observed = SessionLiveness::Missing;
            let channel = row.channel_id;
            let gate =
                host_liveness::tmux_verdict_gate(shared, provider, channel, name, observed, caller);
            match gate.await {
                // A turn start's sessions row write is best effort; no row and no trace keeps main.
                KeyedTeardown::Cleared(_) | KeyedTeardown::RowMissing => RestartProbe::Missing,
                KeyedTeardown::Kept => RestartProbe::Defer,
            }
        }
        probe => probe,
    };
    if verdict == RestartProbe::Defer {
        tracing::info!(
            name,
            caller,
            channel_id = row.channel_id,
            "restart recovery deferred: row and report kept"
        );
    }
    verdict
}

/// The restore reader's poll probe: a Claude row whose host evidence is not local tmux
/// polls its transcript without a tmux probe; any other row keeps the legacy tmux probe.
fn reader_probe(
    provider: &ProviderKind,
    row: &InflightTurnState,
    name: &str,
    runtime_kind: RuntimeHandoffKind,
    output_path: &str,
) -> crate::services::provider::SessionProbe {
    let tmux =
        (!typed(provider, name) || host_liveness::local_tmux(name, Some(row))).then_some(name);
    let probe = crate::services::claude::host_gate::host_poll_probe;
    probe(tmux, provider.clone(), Some(runtime_kind), output_path)
}

/// The session a restore reader follows: its provider, row, tmux name and output.
pub(super) struct RestoredReader {
    pub(super) provider: ProviderKind,
    pub(super) row: InflightTurnState,
    pub(super) name: String,
    pub(super) runtime_kind: RuntimeHandoffKind,
    pub(super) output_path: String,
}

/// How a restore reader ended: hand the session to a watcher from an offset, retry a turn
/// whose session died, or end a finished turn with no handoff.
pub(super) enum RestoredRead {
    HandOff(u64),
    Died,
    Ended,
}

/// Reads restored output to a result; a death the host cannot confirm keeps reading from
/// the same offset, and from then on a terminal and the frames after it wait for the host.
pub(super) fn read_restored_output(
    reader: &RestoredReader,
    mut offset: u64,
    tx: &std::sync::mpsc::Sender<StreamMessage>,
    cancel: Arc<CancelToken>,
) -> Result<RestoredRead, String> {
    let RestoredReader {
        provider,
        row,
        name,
        ..
    } = reader;
    let mut deferred = false;
    loop {
        let probe = reader_probe(
            provider,
            row,
            name,
            reader.runtime_kind,
            &reader.output_path,
        );
        let read = |sender| {
            crate::services::session_backend::read_output_file_until_result(
                &reader.output_path,
                offset,
                sender,
                Some(cancel.clone()),
                probe,
            )
        };
        // Held terminals go out only after the host is asked, so the bridge gets a terminal
        // and its handoff back to back, as on a read that never deferred.
        let (read, held) = if deferred {
            read_holding_terminal(tx, read)
        } else {
            (read(tx.clone()), Vec::new())
        };
        let step = match read {
            Err(error) => Err(error),
            Ok(ReadOutputResult::Completed { offset } | ReadOutputResult::Cancelled { offset })
                if !deferred =>
            {
                Ok(Some(RestoredRead::HandOff(offset)))
            }
            // The bridge finalizes a cancel before it would take a later handoff.
            Ok(ReadOutputResult::Cancelled { .. }) => Ok(Some(RestoredRead::Ended)),
            Ok(ReadOutputResult::Completed { offset }) => Ok(Some(settle_result(reader, offset))),
            Ok(ReadOutputResult::SessionDied { offset: died_at }) => {
                offset = died_at;
                Ok(after_death(reader, died_at))
            }
        };
        for frame in held {
            let _ = tx.send(frame);
        }
        if let Some(end) = step? {
            return Ok(end);
        }
        deferred = true;
        std::thread::sleep(recovery_retry_backoff(3));
    }
}

/// One read whose frames from its first terminal on are held back, in order, while earlier
/// frames stream on.
fn read_holding_terminal<R>(
    tx: &std::sync::mpsc::Sender<StreamMessage>,
    read: impl FnOnce(std::sync::mpsc::Sender<StreamMessage>) -> R,
) -> (R, Vec<StreamMessage>) {
    use crate::services::discord::turn_bridge::is_done_setting_terminal_frame as terminal;
    let (inner_tx, inner_rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let forward = scope.spawn(move || {
            let mut held = Vec::new();
            for frame in inner_rx {
                if !held.is_empty() || terminal(&frame) {
                    held.push(frame);
                } else {
                    let _ = tx.send(frame);
                }
            }
            held
        });
        let read = read(inner_tx);
        (read, forward.join().unwrap_or_default())
    })
}

/// The answer after a read saw its session die; `None` while the pane stays unobserved.
fn after_death(reader: &RestoredReader, died_at: u64) -> Option<RestoredRead> {
    // dcserver restart can read as a death with no new output while the CLI idles.
    match restart_pane_local(&reader.provider, &reader.name, &reader.row) {
        RestartProbe::Alive => {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] ↻ Recovery: session idle but pane alive — handing off to watcher (channel {})",
                reader.row.channel_id
            );
            Some(RestoredRead::HandOff(died_at))
        }
        RestartProbe::Missing => Some(RestoredRead::Died),
        RestartProbe::Defer => {
            let name = reader.name.as_str();
            tracing::info!(name, "restore reader: pane unobserved, reading on");
            None
        }
    }
}

/// A result read past an unobserved pane is handed to a watcher only on a confirmed live pane.
fn settle_result(reader: &RestoredReader, offset: u64) -> RestoredRead {
    #[cfg(any(test, feature = "test-support"))]
    let _settling = reader_trace::Settling::enter();
    match restart_pane_local(&reader.provider, &reader.name, &reader.row) {
        RestartProbe::Alive => RestoredRead::HandOff(offset),
        verdict => {
            let name = reader.name.as_str();
            tracing::info!(name, ?verdict, "restore reader: result kept from a watcher");
            RestoredRead::Ended
        }
    }
}

/// What a restore reader did, for tests: each pane observation (and whether it settled a
/// held result), each RuntimeReady it sent, and how it ended.
#[cfg(any(test, feature = "test-support"))]
#[path = "tmux_probe_reader_hook_test_support.rs"]
mod reader_hook_tests;

#[cfg(any(test, feature = "test-support"))]
pub mod reader_trace {
    pub(in crate::services::discord::recovery_engine) use super::reader_hook_tests::end_of;
    pub use super::reader_hook_tests::{Event, ended, events, runtime_ready};
    pub(super) use super::reader_hook_tests::{Settling, observed};
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    // On a single-worker runtime a sibling task must still run while a probe blocks.
    #[test]
    fn a_blocked_probe_leaves_the_runtime_worker_free() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (heartbeat, gate) = std::sync::mpsc::channel::<()>();
        let probe = runtime.block_on(async move {
            let sibling = tokio::spawn(async move { heartbeat.send(()).ok() });
            let probe = probe_off_worker(move || {
                match gate.recv_timeout(std::time::Duration::from_secs(5)) {
                    Ok(()) => RestartProbe::Alive,
                    Err(_) => RestartProbe::Defer,
                }
            })
            .await;
            sibling.await.unwrap();
            probe
        });
        assert!(
            matches!(probe, RestartProbe::Alive),
            "the probe blocked the only worker"
        );
    }

    fn row(provider: ProviderKind, name: &str) -> InflightTurnState {
        let text = "restart probe fixture".to_string();
        let name = Some(name.to_string());
        InflightTurnState::new(
            provider, 5340, None, 1, 2, 3, text, None, name, None, None, 0,
        )
    }
}

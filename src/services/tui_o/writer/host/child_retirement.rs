use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use tokio::task::JoinHandle;

use super::super::progress::TurnInfo;
use super::{ManagedWriterHandle, WriterStopped, locked, process_readiness};
use crate::services::tui_o::channel_policy::{BootChannels, RetirementTicket};
use crate::services::tui_o::cutover;
use crate::services::tui_o::store::thread_children::ChildStore;

const OWED_READ_LIMIT: Duration = Duration::from_secs(3);
const STOP_LIMIT: Duration = Duration::from_secs(10);

static KEPT: LazyLock<Mutex<BTreeMap<u64, ManagedWriterHandle>>> = LazyLock::new(Mutex::default);

pub fn keep_stoppable(handles: Vec<ManagedWriterHandle>) -> Vec<JoinHandle<()>> {
    let mut detached = Vec::new();
    for handle in handles {
        if cutover::thread_child(handle.channel) {
            locked(&KEPT).insert(handle.channel, handle);
        } else {
            detached.push(handle.into_detached());
        }
    }
    detached
}

#[derive(Debug)]
pub struct RetirementRequest {
    ticket: RetirementTicket,
    writer: u64,
}

impl RetirementRequest {
    fn hosted(ticket: RetirementTicket) -> Option<Self> {
        let writer = process_readiness().hosted_by(ticket.channel())?;
        Some(Self { ticket, writer })
    }
}

pub struct ChildStores;

impl ChildStore for ChildStores {
    type Pinned = RetirementRequest;

    fn pin(&self, thread: u64) -> Option<RetirementRequest> {
        RetirementRequest::hosted(cutover::child_retirement_ticket(thread)?)
    }

    fn pin_unused(&self) -> Vec<(u64, RetirementRequest)> {
        cutover::unused_child_tickets()
            .into_iter()
            .filter_map(|ticket| Some((ticket.channel(), RetirementRequest::hosted(ticket)?)))
            .collect()
    }

    fn busy(&self, pinned: &RetirementRequest) -> BoxFuture<'static, bool> {
        let thread = pinned.ticket.channel();
        let moving = crate::services::session_host::thread_host::switching(thread).is_some();
        match locked(&KEPT).get(&thread) {
            Some(handle) if !moving => (handle.intake_busy)(),
            _ => Box::pin(async { true }),
        }
    }

    fn retire<'a>(
        &'a self,
        pinned: RetirementRequest,
        successor: BoxFuture<'a, Result<bool, String>>,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let stopped = retire_child(pinned, successor).await?;
            tracing::info!(
                channel = stopped.channel,
                writer_generation = stopped.generation,
                "[tui_o] thread child writer settled and its store retired"
            );
            Ok(())
        })
    }
}

struct Transition<'a> {
    snapshot: &'a BootChannels,
    ticket: RetirementTicket,
    committed: bool,
}

impl Drop for Transition<'_> {
    fn drop(&mut self) {
        if !self.committed {
            self.snapshot.abort_child_retirement(&self.ticket);
        }
    }
}

async fn retire_child(
    request: RetirementRequest,
    successor: impl Future<Output = Result<bool, String>> + Send,
) -> Result<WriterStopped, String> {
    let RetirementRequest { ticket, writer } = request;
    let channel = ticket.channel();
    let snapshot = cutover::boot_snapshot().ok_or("no boot channel policy")?;
    if !snapshot.begin_child_retirement(&ticket) {
        return Err("the request no longer names the child's generation and input epoch".into());
    }
    let mut transition = Transition {
        snapshot: &snapshot,
        ticket,
        committed: false,
    };
    let readiness = process_readiness();
    if readiness.hosted_by(channel) != Some(writer) {
        return Err("another writer generation hosts the child".into());
    }
    no_debt(channel, &[]).await?;
    let kept = {
        let mut kept = locked(&KEPT);
        match kept.get(&channel) {
            Some(handle) if handle.generation == writer => kept.remove(&channel),
            _ => None,
        }
    };
    let handle = kept.ok_or("no managed handle of the pinned writer generation")?;
    let stopped = tokio::time::timeout(STOP_LIMIT, handle.stop_and_join())
        .await
        .map_err(|_| "the child writer did not settle in time".to_owned())??;
    if successor.await? {
        return Err("the surviving session rows no longer authorize thread retirement".into());
    }
    transition.committed = true;
    match snapshot.commit_child_retirement(&ticket)? {
        true => Ok(stopped),
        false => Err("an input superseded the retirement".into()),
    }
}

pub async fn no_debt(
    channel: u64,
    exited: &[crate::domain::human_input::native_source::Source],
) -> Result<(Option<usize>, Option<TurnInfo>), String> {
    let owed = process_readiness()
        .undelivered_after(channel, OWED_READ_LIMIT)
        .await
        .ok_or("no fresh read of what the child writer owes")?;
    let incomplete = owed
        .torn_tails
        .iter()
        .filter(|tail| {
            exited.iter().any(|source| {
                tail.path == source.transcript
                    && [tail.dev, tail.ino] == source.file
                    && tail.session_id == source.session_id
            })
        })
        .count();
    let debt = [
        owed.owed,
        owed.notice_owed,
        owed.prepared,
        owed.unsealed,
        owed.uncaptured - incomplete,
        owed.binding_pending,
        owed.posting,
    ];
    if debt.iter().any(|count| *count != 0) {
        return Err(format!("the child writer still owes output: {debt:?}"));
    }
    let remaining = (!owed.cleared_rejection).then_some(owed.unresolved);
    Ok((remaining, owed.turn))
}

pub async fn drained(channel: u64, limit: Duration) -> Result<Option<usize>, String> {
    wait_for_drain(channel, limit, DrainMode::Observe).await
}

pub async fn drain_for_release(channel: u64, limit: Duration) -> Result<Option<usize>, String> {
    wait_for_drain(channel, limit, DrainMode::Release).await
}

enum DrainMode {
    Observe,
    Release,
}

async fn wait_for_drain(
    channel: u64,
    limit: Duration,
    mode: DrainMode,
) -> Result<Option<usize>, String> {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        let attempt = async {
            if matches!(mode, DrainMode::Release) {
                process_readiness().clear_blocked(channel).await?;
            }
            no_debt(channel, &[]).await.map(|(remaining, _)| remaining)
        };
        match tokio::time::timeout_at(deadline, attempt)
            .await
            .map_err(|_| "child writer drain timed out")?
        {
            Err(_) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            settled => return settled,
        }
    }
}

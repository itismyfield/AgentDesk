use super::*;
use crate::services::tui_o::shadow::capture::{Fingerprint, stat};
use crate::services::tui_o::store::{clear_end, codex_end, restart_end, wake_writer};
use std::time::SystemTime;

async fn unused<I: HostIo>(
    io: &I,
    (channel, provider): (u64, ShadowProvider),
    root: &Path,
) -> Option<impl Fn() -> bool + Send + use<I>> {
    cutover::with_boot_channels(|boot| boot?.settled().take(&channel))?;
    let store = OStore::existing(root)?;
    let cursors = store.peek_cursors(channel).ok()?;
    let applied = store.peek_binding_checkpoint(channel).ok()?;
    let applied = store.read_init(channel).ok()??.binding_floor(applied);
    let log = io.bindings(channel, provider);
    let bindings = log.subscribe(channel);
    let bound = log.binding_events_since(channel, applied.unwrap_or(0));
    let file = format!("{channel}.json");
    let ends = [
        root.join(restart_end::DIR_NAME).join(channel.to_string()),
        root.join(clear_end::DIR_NAME).join(&file),
        root.join(codex_end::DIR_NAME).join(&file),
    ];
    let sources = cursors.iter().map(|cursor| cursor.source.path.clone());
    let paths: Vec<_> = sources.chain(ends).collect();
    let look = move || -> Vec<Option<Fingerprint>> {
        let stamp = |path| Fingerprint::of(&stat::path(path).ok()?).ok();
        paths.iter().map(stamp).collect()
    };
    let (seen, now) = (look(), SystemTime::now());
    let old = |at: &Fingerprint| ChannelStore::outlived_retention(at.modified, now);
    if cursors.is_empty() || !bound.ok()?.is_empty() || !seen.iter().flatten().all(old) {
        return None;
    }
    let native = io.native_inputs(channel, provider);
    if let Some(port) = &native {
        port.inner.retry().await;
        if port.inner.retry_pending() {
            return None;
        }
    }
    let work = native.as_ref().map(|port| port.inner.work_stamp());
    let worked = move || {
        let now = native.as_ref().map(|port| port.inner.work_stamp());
        now != work && now.is_some_and(|now| now.is_ready())
    };
    (!io.intake_busy(channel).await)
        .then_some(move || look() != seen || bindings.has_changed().unwrap_or(true) || worked())
}

pub(super) async fn wait<I: HostIo>(
    io: &I,
    (channel, provider): (u64, ShadowProvider),
    (root, candidate, gate): (&Path, &Candidate, &Arc<OwnershipGate>),
    (readiness, stopping): (&Readiness, &watch::Receiver<bool>),
) {
    let Some(used) = unused(io, (channel, provider), root).await else {
        return;
    };
    if io.port_for(channel).await.is_err() || !candidate.confirm_store() {
        return;
    }
    let (owing, (_open, resumed)) = (Owing::default(), watch::channel(true));
    let (published, demand) = (owing.published.subscribe(), owing.demand.clone());
    let owed = OwedView { published, demand };
    readiness.track(channel, Arc::clone(gate), (resumed, owed, stopping.clone()));
    while !used() && !owing.demand.wanted() {
        let (ready, before) = (owned_now(gate), readiness.is_ready(channel));
        readiness.set(channel, ready);
        if ready && !before {
            wake_writer(channel);
            io.input_ready(channel, provider);
        }
        tokio::time::sleep(actor::POLL_INTERVAL).await;
    }
    readiness.set(channel, false);
    locked(&readiness.live).remove(&channel);
}

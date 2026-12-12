//! The Unbound read a supervisor tick makes, counted under its own PG census path.
use super::*;
use tracing::Instrument as _;

pub async fn read(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    watch: Arc<Mutex<Watch>>,
) -> (Observed, Stamp) {
    read_fresh(shared, provider, channel, watch)
        .instrument(crate::logging::pg_census::path("turn_presence.unbound"))
        .await
}

async fn read_fresh(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    watch: Arc<Mutex<Watch>>,
) -> (Observed, Stamp) {
    // Invalidate before the first core, DB or tmux await; old workers cannot install afterwards.
    let (generation, revision) = {
        let mut guard = lock(&watch);
        guard.key = None;
        guard.outcome = crate::services::discord::turn_presence::activity::Outcome::Rebuilding;
        guard.generation += 1;
        guard.revision += 1;
        (guard.generation, guard.revision)
    };
    let config = crate::config_live_reload::current();
    let runtime_root = crate::config::runtime_root();
    let basis = shared
        .core
        .lock()
        .await
        .sessions
        .get(&channel)
        .and_then(|s| s.channel_name.clone());
    let ports = Arc::new(LivePorts {
        #[cfg(any(test, feature = "test-support"))]
        root: crate::services::tui_prompt_dedupe::binding_events::test_root(),
    });
    let result = collect(shared, provider, channel, ports).await;
    let superseded = result
        .as_ref()
        .is_err_and(|error| ownership::superseded_error(error));
    let (mut answer, snapshot, namespace, hold) = match result {
        Ok((answer, snapshot, namespace, hold)) => (answer, Some(snapshot), Some(namespace), hold),
        Err(error) => (
            observed(
                Activity::Unknown,
                if ownership::superseded_error(&error) {
                    "superseded"
                } else {
                    "session_probe_failed"
                },
            ),
            None,
            None,
            None,
        ),
    };
    let notice = snapshot.as_ref().map_or_else(
        || {
            crate::services::discord::turn_presence::activity::NoticeObservation::bound(
                answer.reason,
                None,
            )
        },
        |snapshot| snapshot.notice(shared, answer, hold.as_ref()),
    );
    let mut stamp = Stamp {
        notice,
        shared: Arc::downgrade(shared),
        channel,
        basis,
        config,
        runtime_root,
        generation,
        revision,
        snapshot,
        namespace,
        superseded,
    };
    if answer.reason == "superseded" || stamp.validate_collected(&watch).await.is_none() {
        answer = observed(Activity::Unknown, "superseded");
        stamp.superseded = true;
    }
    hold_leaf::settle(channel.get(), answer.reason, hold.as_ref());
    let inputs = stamp
        .snapshot
        .as_ref()
        .map(|s| (&s.files.candidates, s.scope(shared).result));
    tracing::debug!(channel_id = channel.get(), ?inputs, namespace = ?stamp.namespace.as_ref().map(|n| n.diagnostics()), inventory = ?stamp.namespace.as_ref().map(|n| &n.inventory), result = ?answer, "unbound activity observation");
    (answer, stamp)
}
async fn collect(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    ports: Arc<LivePorts>,
) -> Result<(Observed, Snapshot, Observation, Option<HoldLeaf>), String> {
    let (snapshot, namespace, next) =
        Snapshot::collect_pair(shared, provider, channel, ports).await?;
    let candidates = snapshot.files.candidates.clone();
    let owners = snapshot.effective_owners();
    let verdict = snapshot.verdict(shared, &namespace.inventory);
    if snapshot
        .herdr_admission
        .as_ref()
        .is_some_and(|a| a.admitted)
        || !snapshot.same_inputs(&next)
    {
        return Ok((
            observed(Activity::Unknown, "superseded"),
            snapshot,
            namespace,
            None,
        ));
    }
    let (exact, canonical) = (&snapshot.exact, &snapshot.canonical);
    let (answer, hold) = match verdict {
        Verdict::Absent(_) => (observed(Activity::Idle, "no_session"), None),
        Verdict::Hold("watcher_unbound") => (observed(Activity::Unknown, "watcher_unbound"), None),
        Verdict::Hold("probe_failed") => {
            (observed(Activity::Unknown, "session_probe_failed"), None)
        }
        Verdict::Hold(leaf) => (
            observed(Activity::Unknown, "session_identity_unresolved"),
            Some(HoldLeaf::of(
                leaf,
                &candidates,
                exact,
                canonical,
                &namespace.inventory,
                &owners,
            )),
        ),
    };
    Ok((answer, snapshot, namespace, hold))
}

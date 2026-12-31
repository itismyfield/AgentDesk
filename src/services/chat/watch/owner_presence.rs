use super::*;
use crate::services::cluster::{intake_router_hook::worker_heartbeat_lease_secs, node_registry};

async fn read(pool: Option<&sqlx::PgPool>, owner: &str, channel: u64) -> Observed {
    let Some(pool) = pool else {
        return observed(Activity::Unknown, "owner_probe_failed");
    };
    let lease = worker_heartbeat_lease_secs();
    let Ok(state) = node_registry::channel_presence(pool, owner, channel, lease).await else {
        return observed(Activity::Unknown, "owner_probe_failed");
    };
    match state.as_deref() {
        Some("working") => observed(Activity::Busy, "working"),
        Some("blocked") => observed(Activity::Busy, "permission_pending"),
        Some("done") => observed(Activity::Idle, "done"),
        Some("idle") => observed(Activity::Idle, "idle"),
        _ => observed(Activity::Unknown, "owner_presence_unknown"),
    }
}

impl<E: Effects> Supervisor<E> {
    pub(super) async fn follow_owner(
        &self,
        channel: u64,
        presence: &Arc<Mutex<Presence>>,
        now: Instant,
        owner: String,
    ) {
        #[cfg(unix)]
        self.quiet_unbound.forget(channel);
        let pool = self.effects.presence_pool();
        let mut answer = read(pool, &owner, channel).await;
        if answer.reason == "owner_presence_unknown"
            && let Some(pool) = pool
        {
            use crate::db::dispatched_sessions::hosted_execution::HostedLookup;
            use crate::services::chat::session_canonical_identity::lookup_hosted;
            let scope = self.effects.notice_scope(channel);
            let current = lookup_hosted(
                pool,
                &scope.token_hash,
                &scope.provider,
                &channel.to_string(),
            )
            .await;
            if let HostedLookup::Found(row) = current
                && let Some(record) = row.disconnected_retired()
                && record.external().is_none()
                && record.owner.owner_node == owner
            {
                answer = observed(Activity::Idle, "idle");
            }
        }
        let waiting = self.effects.mailbox(channel).await;
        if !self.effects.supervises(channel)
            || self.effects.remote_owner(channel).as_ref() != Some(&owner)
        {
            return;
        }
        let reading = Reading::bound(answer, None, None, None);
        let actions = {
            let mut presence = lock(presence);
            presence.remote = true;
            apply(
                &mut presence,
                channel,
                now,
                &reading,
                waiting,
                self.effects.agent_id(channel),
            )
        };
        for action in actions {
            self.act(channel, presence, action).await;
        }
    }
}

pub fn snapshot() -> serde_json::Value {
    let mut channels = adk_runtime::services::agy_acp::relay::launch::recorded_channels();
    channels.extend(lock(&PRESENCE).keys().copied());
    let signal =
        |p: &Presence| serde_json::json!([p.state(), p.activity_since.map(|at| at.timestamp())]);
    let read = |id: u64| {
        let local = query(id, |p| (!p.remote).then(|| signal(p)))??;
        Some((id.to_string(), local))
    };
    channels.into_iter().filter_map(read).collect()
}

pub fn turn_busy(channel: Option<&str>) -> Option<bool> {
    let channel = channel?.trim().parse().ok()?;
    match query(channel, |p| p.observed.activity)? {
        Activity::Busy => Some(true),
        Activity::Idle => Some(false),
        Activity::Unknown => None,
    }
}

fn query<T>(channel: u64, read: impl FnOnce(&Presence) -> T) -> Option<T> {
    if transcript_turns(channel) {
        if retired_thread(channel) {
            return None;
        }
        let presence = lock(&PRESENCE).get(&channel)?.clone();
        let presence = lock(&presence);
        return presence.notice.is_some().then(|| read(&presence));
    }
    use adk_runtime::services::agy_acp::relay::{
        launch::recorded_state,
        output::{RecordedTerminal::Stop, StopReason},
    };
    let turn = recorded_state(channel)?;
    let observed = match turn.terminal {
        None if turn.permission_pending => observed(Activity::Busy, "permission_pending"),
        None => observed(Activity::Busy, "working"),
        Some(Stop(StopReason::Cancelled)) => observed(Activity::Idle, "idle"),
        Some(Stop(StopReason::Other(_))) => return None,
        Some(Stop(StopReason::Refusal)) => observed(Activity::Idle, "error"),
        Some(Stop(_)) if !turn.failed => observed(Activity::Idle, "done"),
        Some(_) => observed(Activity::Idle, "error"),
    };
    Some(read(&Presence {
        observed,
        observed_at: turn.since,
        activity_since: turn.state_since,
        ..Presence::default()
    }))
}

pub fn status(channel: u64) -> Option<serde_json::Value> {
    query(channel, Presence::json)
}

use super::*;
use crate::services::cluster::node_registry;

async fn read(pool: Option<&sqlx::PgPool>, owner: &str, channel: u64) -> Observed {
    let Some(pool) = pool else {
        return observed(Activity::Unknown, "owner_probe_failed");
    };
    let Ok(state) = node_registry::channel_presence(pool, owner, channel).await else {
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
        let answer = read(self.effects.presence_pool(), &owner, channel).await;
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

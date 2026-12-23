//! Fresh placement may precede source restoration while this host owns the channel.

use super::*;

pub fn initial_fresh_refusal(channel: u64) -> Option<&'static str> {
    let readiness = process_readiness();
    let actors = locked(&readiness.live);
    let Some(live) = actors.get(&channel) else {
        return Some("host_missing");
    };
    let owned = owned_now(&live.gate);
    if !owned {
        return Some("ownership_not_owned");
    }
    if *live.stopping.borrow() {
        return Some("stopping");
    }
    if live.halted_fresh {
        return None;
    }
    if live.resumed.has_changed().is_err() {
        return Some("actor_closed");
    }
    if live.submission.is_none() {
        return Some("writer_sources_unready");
    }
    None
}

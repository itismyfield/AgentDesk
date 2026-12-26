use super::*;

impl Readiness {
    pub(crate) fn live_fresh_input(&self, channel: u64) -> Option<Result<(), &'static str>> {
        let actors = locked(&self.live);
        let live = actors.get(&channel)?;
        Some(if !owned_now(&live.gate) {
            Err("ownership_not_owned")
        } else if *live.stopping.borrow() {
            Err("stopping")
        } else if !live.halted_fresh && live.resumed.has_changed().is_err() {
            Err("actor_closed")
        } else {
            Ok(())
        })
    }
}

pub fn initial_fresh_refusal(channel: u64) -> Option<&'static str> {
    process_readiness()
        .live_fresh_input(channel)
        .unwrap_or(Err("host_missing"))
        .err()
}

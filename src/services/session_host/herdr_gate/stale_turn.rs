use super::*;

impl HerdrTarget {
    pub(in crate::services::session_host) fn idle_for_stale_turn(&self) -> bool {
        let gate = &self.0;
        let Ok(witness) = gate.transport.server_witness() else {
            return false;
        };
        if gate.verify_pane(&witness).is_err() {
            return false;
        }
        let call = gate.call(contract::capture_ansi_request(&gate.pane, -80));
        let reply = gate.transport.call_with_witness(&call, &witness);
        let capture = contract::capture_result(&call, reply, &gate.pane);
        capture.is_ok_and(|pane| {
            crate::services::claude::herdr_turn::composer::restored_screen_idle(&pane)
        }) && gate.verify_pane(&witness).is_ok()
    }
}

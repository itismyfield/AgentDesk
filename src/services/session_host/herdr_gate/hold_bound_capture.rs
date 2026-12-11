//! Read the foreground list of the stored pane on the same server.
use super::{ForegroundProcesses, HerdrTarget, Reads, pane_probe};

impl HerdrTarget {
    /// A listed foreground tool keeps the execution busy.
    pub fn hold_bound_foreground_idle(&self) -> Result<bool, ()> {
        let pane = &self.0;
        let expected = pane.expected.as_ref().ok_or(())?;
        let witness = pane.transport.server_witness().map_err(|_| ())?;
        let reads = Reads {
            transport: pane.transport.as_ref(),
            next_id: &pane.next_id,
            pane: &pane.pane,
        };
        let (processes, answered) = reads.processes();
        let (root, foreground) = processes.map_err(|_| ())?;
        if answered.ok().as_ref() != Some(&witness)
            || root != Some(expected.root.pid)
            || [&expected.root, &expected.provider_process]
                .into_iter()
                .any(|stamp| {
                    pane_probe::recorded_process(pane.os.as_ref(), stamp)
                        != pane_probe::RecordedProcess::ExactAlive
                })
            || pane.os.parent(expected.provider_process.pid) != Ok(expected.root.pid)
        {
            return Err(());
        }
        if let ForegroundProcesses::Listed(pids) = foreground {
            if !pids.contains(&expected.provider_process.pid) {
                return Err(());
            }
            if pids
                .iter()
                .any(|&pid| pid != expected.root.pid && pid != expected.provider_process.pid)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

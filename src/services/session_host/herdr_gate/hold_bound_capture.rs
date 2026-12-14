//! Read the foreground list of the stored pane on the same server.
use super::{ForegroundProcesses, HerdrTarget, Reads, pane_probe};

impl HerdrTarget {
    /// A listed foreground tool keeps the execution busy.
    pub fn hold_bound_foreground_idle(&self) -> Result<bool, ()> {
        self.recorded_foreground_idle(true)
    }

    pub fn expiry_foreground_idle(&self) -> Result<bool, ()> {
        self.recorded_foreground_idle(false)
    }

    fn recorded_foreground_idle(&self, unreported_permits: bool) -> Result<bool, ()> {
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
        foreground_idle(
            foreground,
            expected.root.pid,
            expected.provider_process.pid,
            unreported_permits,
        )
    }
}

fn foreground_idle(
    foreground: ForegroundProcesses,
    root: u32,
    provider: u32,
    unreported_permits: bool,
) -> Result<bool, ()> {
    match foreground {
        ForegroundProcesses::Listed(pids) if pids.contains(&provider) => {
            Ok(pids.iter().all(|&pid| pid == root || pid == provider))
        }
        ForegroundProcesses::Unreported if unreported_permits => Ok(true),
        _ => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiration_needs_a_reported_idle_process_list() {
        let observe = |pids| foreground_idle(ForegroundProcesses::Listed(pids), 1, 2, false);
        assert_eq!(observe(vec![1, 2]), Ok(true));
        assert_eq!(observe(vec![1, 2, 3]), Ok(false));
        assert_eq!(observe(vec![1]), Err(()));
        assert_eq!(
            foreground_idle(ForegroundProcesses::Unreported, 1, 2, false),
            Err(())
        );
        assert_eq!(
            foreground_idle(ForegroundProcesses::Unreported, 1, 2, true),
            Ok(true)
        );
    }
}

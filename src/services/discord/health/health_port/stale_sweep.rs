use futures::future::BoxFuture;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AxisBSite {
    #[cfg(unix)]
    ProbeAutoHealReattach,
    WatchdogStaleIdle,
    WatchdogExplicitBackground,
    #[cfg(unix)]
    RelayDeadReattach,
    #[cfg(unix)]
    ProbeAutoHeal,
    PolicyTickStaleSweep,
    BootReconcileSweep,
}

impl AxisBSite {
    pub fn is_stale_sweep(self) -> bool {
        matches!(self, Self::PolicyTickStaleSweep | Self::BootReconcileSweep)
    }
}

pub trait StaleSweepPort<Site>: Sync {
    fn automatic_stale_sweep_warrants<'a>(
        &'a self,
        session_key: &'a str,
        provider_name: &'a str,
        channel_id: Option<&'a str>,
        site: Site,
    ) -> BoxFuture<'a, bool>;
}

pub fn stale_sweep_port<Site, R: StaleSweepPort<Site>>(
    registry: Option<&R>,
) -> Option<&dyn StaleSweepPort<Site>> {
    registry.map(|registry| registry as &dyn StaleSweepPort<Site>)
}

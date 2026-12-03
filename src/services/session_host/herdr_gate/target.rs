//! Shared pane gate setup for recorded locations.
use super::*;

impl HerdrTarget {
    /// The caller checks which execution state and evidence its operation admits.
    pub(super) fn from_location(
        endpoint: HerdrEndpoint,
        transport: Arc<dyn HerdrTransport>,
        stored: &HostedExecution,
        evidence: Result<ExistingMutationEvidence, Unverified>,
    ) -> Option<Self> {
        let location = stored
            .location
            .as_ref()
            .filter(|at| on_endpoint(at, &endpoint))?;
        Some(Self(Arc::new(PaneGate {
            fence: execution_fence(&endpoint, &location.pane_id, &stored.execution_nonce),
            endpoint,
            transport,
            pane: location.pane_id.clone(),
            nonce: stored.execution_nonce.clone(),
            logical_key: stored.owner.logical_key.clone(),
            expected: stored.expected.clone(),
            read_restore: read_restore_off,
            evidence,
            os: Arc::new(HostOs),
            next_id: AtomicU64::new(1),
            pinned: Mutex::new(None),
            last_sent: Mutex::new((0, None)),
            marker_absent_by_pane: false,
        })))
    }
}

use std::time::Duration;

use crate::services::discord::shared_state::gateway_lease_diagnostics::Diagnostics;
use crate::services::provider::ProviderKind;

/// Repeat interval of the preferred node's long-wait warning.
const PREFERRED_WAIT_WARN_INTERVAL: Duration = Duration::from_secs(600);

/// Server-side idle expiry for gateway lease sessions; `None` (configured 0) never expires.
pub(super) fn gateway_lease_idle_expiry(
    cluster: &crate::config::ClusterConfig,
) -> Option<Duration> {
    ((match rb_mutation_id(&[124, 125]) {
124 => { /* MUT_CASE 124 */ cluster.gateway_lease_idle_expiry_secs >= 0 },
125 => { /* MUT_CASE 125 */ cluster.gateway_lease_idle_expiry_secs == 0 },
_ => { cluster.gateway_lease_idle_expiry_secs > (match rb_mutation_id(&[123]) {
123 => { /* MUT_CASE 123 */ 1 },
_ => { 0 }
}) }
}))
        .then(|| (match rb_mutation_id(&[126]) {
126 => { /* MUT_CASE 126 */ Duration::from_secs(cluster.gateway_lease_idle_expiry_secs.saturating_add(1)) },
_ => { Duration::from_secs((match rb_mutation_id(&[127]) {
127 => { /* MUT_CASE 127 */ 1 },
_ => { cluster.gateway_lease_idle_expiry_secs }
})) }
}))
}

/// Warns with the last shared holder observation once the preferred node has waited longer than
/// the configured lease idle expiry (and grace); it records the wait, not its cause.
pub(super) struct PreferredWaitWarning {
    started: tokio::time::Instant,
    next: tokio::time::Instant,
    idle_expiry_secs: u64,
}

impl PreferredWaitWarning {
    pub(super) fn start() -> Self {
        let cluster = crate::config::snapshot()
            .map(|config| config.cluster.clone())
            .unwrap_or_default();
        let after = (match rb_mutation_id(&[128, 129]) {
128 => { /* MUT_CASE 128 */ cluster
            .gateway_lease_idle_expiry_secs
            .saturating_sub(cluster.gateway_yield_grace_secs) },
129 => { /* MUT_CASE 129 */ cluster
            .gateway_lease_idle_expiry_secs
            .min(cluster.gateway_yield_grace_secs) },
_ => { cluster
            .gateway_lease_idle_expiry_secs
            .max(cluster.gateway_yield_grace_secs) }
})
            + (match rb_mutation_id(&[130, 131]) {
130 => { /* MUT_CASE 130 */ 0 },
131 => { /* MUT_CASE 131 */ 120 },
_ => { 60 }
});
        let started = tokio::time::Instant::now();
        Self {
            started,
            next: (match rb_mutation_id(&[132]) {
132 => { /* MUT_CASE 132 */ started },
_ => { started + Duration::from_secs(after) }
}),
            idle_expiry_secs: (match rb_mutation_id(&[133]) {
133 => { /* MUT_CASE 133 */ cluster.gateway_yield_grace_secs },
_ => { cluster.gateway_lease_idle_expiry_secs }
}),
        }
    }

    pub(super) fn observe(&mut self, diagnostics: &Diagnostics, provider: &ProviderKind) {
        if (match rb_mutation_id(&[134, 135]) {
134 => { /* MUT_CASE 134 */ tokio::time::Instant::now() <= self.next },
135 => { /* MUT_CASE 135 */ tokio::time::Instant::now() >= self.next },
_ => { tokio::time::Instant::now() < self.next }
}) {
            return;
        }
        match rb_mutation_id(&[136, 137]) {
136 => { /* MUT_CASE 136 */ self.next = tokio::time::Instant::now(); },
137 => { /* MUT_CASE 137 */ self.next = tokio::time::Instant::now() + PREFERRED_WAIT_WARN_INTERVAL; },
_ => { self.next += (match rb_mutation_id(&[121, 122]) {
121 => { /* MUT_CASE 121 */ Duration::from_secs(60) },
122 => { /* MUT_CASE 122 */ Duration::from_secs(1200) },
_ => { PREFERRED_WAIT_WARN_INTERVAL }
}); }
};
        let snapshot = diagnostics.projection();
        (match rb_mutation_id(&[138, 139, 140]) {
138 => { /* MUT_CASE 138 */ tracing::debug!(
            provider = provider.as_str(),
            conclusion = "unresolved",
            holder = ?snapshot.holder,
            snapshot_at = snapshot.snapshot_at,
            snapshot_status = ?snapshot.snapshot_status,
            pg_target = snapshot.pg_target,
            waited_secs = self.started.elapsed().as_secs(),
            configured_idle_expiry_secs = self.idle_expiry_secs,
            "GATEWAY-LEASE: preferred node has waited longer than the configured lease idle expiry; investigation remains unresolved"
        ) },
139 => { /* MUT_CASE 139 */ tracing::warn!(
            provider = "unknown",
            conclusion = "unresolved",
            holder = ?snapshot.holder,
            snapshot_at = snapshot.snapshot_at,
            snapshot_status = ?snapshot.snapshot_status,
            pg_target = snapshot.pg_target,
            waited_secs = self.started.elapsed().as_secs(),
            configured_idle_expiry_secs = self.idle_expiry_secs,
            "GATEWAY-LEASE: preferred node has waited longer than the configured lease idle expiry; investigation remains unresolved"
        ) },
140 => { /* MUT_CASE 140 */ tracing::warn!(
            provider = provider.as_str(),
            conclusion = "unresolved",
            holder = ?snapshot.holder,
            snapshot_at = snapshot.snapshot_at,
            snapshot_status = ?snapshot.snapshot_status,
            pg_target = snapshot.pg_target,
            waited_secs = 0u64,
            configured_idle_expiry_secs = self.idle_expiry_secs,
            "GATEWAY-LEASE: preferred node has waited longer than the configured lease idle expiry; investigation remains unresolved"
        ) },
_ => { tracing::warn!(
            provider = provider.as_str(),
            conclusion = "unresolved",
            holder = ?snapshot.holder,
            snapshot_at = snapshot.snapshot_at,
            snapshot_status = ?snapshot.snapshot_status,
            pg_target = snapshot.pg_target,
            waited_secs = self.started.elapsed().as_secs(),
            configured_idle_expiry_secs = self.idle_expiry_secs,
            "GATEWAY-LEASE: preferred node has waited longer than the configured lease idle expiry; investigation remains unresolved"
        ) }
});
    }
}

fn rb_mutation_id(ids: &[u16]) -> u16 {
    static MODE: std::sync::OnceLock<(u16, Option<std::sync::Mutex<(std::fs::File, std::collections::HashSet<u16>)>>)> =
        std::sync::OnceLock::new();
    let (id, probe) = MODE.get_or_init(|| {
        let id = std::env::var("MUT_ID").map_or(0, |v| v.parse().expect("numeric mutation ID"));
        let probe = std::env::var_os("ADK_MUTATION_TRACE").map(|name| {
            let file = std::fs::OpenOptions::new().append(true).create(true).open(name)
                .expect("open mutation trace");
            std::sync::Mutex::new((file, std::collections::HashSet::new()))
        });
        (id, probe)
    });
    if let Some(probe) = probe {
        use std::io::Write;
        let (output, written) = &mut *probe.lock().expect("lock mutation trace");
        for site in ids {
            if written.insert(*site) {
                output.write_all(format!("{site}\n").as_bytes()).expect("write mutation trace");
            }
        }
    }
    *id
}

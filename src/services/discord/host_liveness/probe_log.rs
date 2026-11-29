use std::path::Path;
use std::sync::LazyLock;

use crate::logging::observation::{Change, Observations};
use crate::services::tmux_common::host_marker::HostKindMarker;
use crate::services::tmux_common::session_dead_marker_path;

pub(super) fn observe(name: &str, marker: &HostKindMarker, row_tmux: Option<bool>, admitted: bool) {
    // A new wrapper death marker changes the evidence for a deferred liveness probe.
    let pane_dead_marker = (!admitted).then(|| Path::new(&session_dead_marker_path(name)).exists());
    type Deferral = (HostKindMarker, Option<bool>, bool);
    // A marker-only observation has no evidence about the row seen by other probes.
    type Probe = (String, bool);
    static OBSERVATIONS: LazyLock<Observations<Probe, Option<Deferral>>> =
        LazyLock::new(Observations::default);
    let change = OBSERVATIONS.record(
        (name.to_owned(), row_tmux.is_some()),
        pane_dead_marker.map(|dead| (marker.clone(), row_tmux, dead)),
    );
    if !admitted {
        adk_runtime::log_observation!(
            Change::First,
            INFO,
            target: "agentdesk::services::discord::host_liveness",
            name,
            ?marker,
            row_present = row_tmux.is_some(),
            row_tmux,
            pane_dead_marker,
            "tmux probe deferred: host is not tmux"
        );
    } else if change == Change::Changed {
        tracing::info!(
            target: "agentdesk::services::discord::host_liveness",
            name,
            ?marker,
            row_present = row_tmux.is_some(),
            row_tmux,
            "tmux probe resumed"
        );
    }
}

#[cfg(test)]
mod log_tests;

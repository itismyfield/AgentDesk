use std::sync::LazyLock;

use super::{session_temp_path, session_temp_path_read_only};
use crate::domain::host_observation::HostKind;
pub use crate::domain::host_observation::HostKindMarker;
use crate::logging::observation::{Change, Observations};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionPresence {
    Present,
    Missing,
    ProbeFailed,
}

const HOST_KIND_TEMP_EXT: &str = "host_kind";

pub fn read_host_kind_marker(session_name: &str) -> HostKindMarker {
    match stored_host_kind(session_name) {
        HostKindMarker::Absent if super::adopted::by_logical(session_name).is_some() => {
            HostKindMarker::Known(HostKind::Herdr)
        }
        stored => stored,
    }
}

pub(super) fn stored_host_kind(session_name: &str) -> HostKindMarker {
    let path = session_temp_path_read_only(session_name, HOST_KIND_TEMP_EXT);
    match std::fs::read_to_string(&path) {
        Ok(raw) => match HostKind::from_persisted(raw.trim()) {
            Some(kind) => HostKindMarker::Known(kind),
            None => HostKindMarker::Unrecognized(raw),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => HostKindMarker::Absent,
        Err(error) => HostKindMarker::ReadFailed(format!("{path}: {error}")),
    }
}

pub fn record_tmux_host_marker(session_name: &str) {
    let path = session_temp_path(session_name, HOST_KIND_TEMP_EXT);
    if let Err(error) = std::fs::write(&path, HostKind::Tmux.as_str()) {
        tracing::warn!(session_name, %path, %error, "host kind marker write failed");
    }
}

pub fn marker_is_tmux(marker: &HostKindMarker) -> bool {
    matches!(
        marker,
        HostKindMarker::Absent | HostKindMarker::Known(HostKind::Tmux)
    )
}

pub fn marker_refusal(tmux_name: &str) -> Option<String> {
    let marker = read_host_kind_marker(tmux_name);
    let tmux = marker_is_tmux(&marker);
    static OBSERVATIONS: LazyLock<Observations<String, Option<HostKindMarker>>> =
        LazyLock::new(Observations::default);
    let change = OBSERVATIONS.record(tmux_name.to_owned(), (!tmux).then(|| marker.clone()));
    if !tmux {
        crate::logging::observation::log_observation!(
            change, INFO, target: "agentdesk::services::session_host::operation_policy",
            name = tmux_name, ?marker, row_present = false, "tmux probe deferred: host is not tmux"
        );
    } else if change == Change::Changed {
        tracing::info!(
            target: "agentdesk::services::session_host::operation_policy",
            name = tmux_name, ?marker, row_present = false, "tmux probe resumed"
        );
    }
    (!tmux).then(|| format!("the host marker of {tmux_name} is not tmux"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marker_path(session: &str) -> String {
        session_temp_path(session, HOST_KIND_TEMP_EXT)
    }

    #[test]
    fn host_kind_marker_reports_every_on_disk_state_without_a_tmux_default() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let session = "AgentDesk-claude-host-marker";
        assert_eq!(read_host_kind_marker(session), HostKindMarker::Absent);

        for (written, expected) in [
            ("tmux", HostKindMarker::Known(HostKind::Tmux)),
            ("herdr\n", HostKindMarker::Known(HostKind::Herdr)),
            ("process", HostKindMarker::Known(HostKind::Process)),
            ("zellij", HostKindMarker::Unrecognized("zellij".to_string())),
            ("Herdr", HostKindMarker::Unrecognized("Herdr".to_string())),
            ("herd", HostKindMarker::Unrecognized("herd".to_string())),
            ("", HostKindMarker::Unrecognized(String::new())),
        ] {
            std::fs::write(marker_path(session), written).unwrap();
            assert_eq!(read_host_kind_marker(session), expected, "{written:?}");
        }

        std::fs::write(marker_path(session), [0xff, 0xfe]).unwrap();
        assert!(matches!(
            read_host_kind_marker(session),
            HostKindMarker::ReadFailed(_)
        ));
        std::fs::remove_file(marker_path(session)).unwrap();
        std::fs::create_dir(marker_path(session)).unwrap();
        assert!(
            matches!(
                read_host_kind_marker(session),
                HostKindMarker::ReadFailed(_)
            ),
            "an unreadable marker must not read as absent"
        );
    }
}

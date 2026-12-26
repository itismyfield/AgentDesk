use super::session_temp_path_read_only;
use crate::domain::host_observation::HostKind;
pub use crate::domain::host_observation::HostKindMarker;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionPresence {
    Present,
    Missing,
    ProbeFailed,
}

const HOST_KIND_TEMP_EXT: &str = "host_kind";

pub fn read_host_kind_marker(session_name: &str) -> HostKindMarker {
    let adopted = || {
        let record = super::adopted::by_logical(session_name)?;
        HostKind::from_persisted(&record.location.as_ref()?.host)
    };
    match stored_host_kind(session_name) {
        HostKindMarker::Absent => adopted().map_or(HostKindMarker::Absent, HostKindMarker::Known),
        stored => stored,
    }
}

pub fn stored_host_kind(session_name: &str) -> HostKindMarker {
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

#[cfg(test)]
mod tests {
    use super::super::session_temp_path;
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
            ("tmux", HostKindMarker::Unrecognized("tmux".into())),
            ("herdr\n", HostKindMarker::Known(HostKind::Herdr)),
            ("process", HostKindMarker::Unrecognized("process".into())),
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

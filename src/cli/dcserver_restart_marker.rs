use crate::services::discord::restart_report::RestartReportContext;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const QUICK_RESTART_SOURCE: &str = "agentdesk-cli";
const QUICK_RESTART_SCOPE: &str = "dcserver";

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RestartMarkerOwner {
    nonce: Option<String>,
    source: Option<String>,
    scope: Option<String>,
}

impl RestartMarkerOwner {
    fn from_content(content: &str) -> Self {
        Self {
            nonce: marker_field(content, "nonce"),
            source: marker_field(content, "source"),
            scope: marker_field(content, "scope"),
        }
    }

    fn from_path(path: &Path) -> io::Result<Self> {
        fs::read_to_string(path).map(|content| Self::from_content(&content))
    }
}

impl fmt::Display for RestartMarkerOwner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let source = self.source.as_deref().unwrap_or("unknown");
        let scope = self.scope.as_deref().unwrap_or("unknown");
        let nonce = self.nonce.as_deref().unwrap_or("unknown");
        write!(formatter, "source={source}, scope={scope}, nonce={nonce}")
    }
}

#[derive(Debug)]
pub(crate) enum RestartMarkerCreateError {
    AlreadyOwned(RestartMarkerOwner),
    Io(io::Error),
}

impl fmt::Display for RestartMarkerCreateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyOwned(owner) => write!(formatter, "restart already owned ({owner})"),
            Self::Io(error) => error.fmt(formatter),
        }
    }
}

pub(crate) struct QuickRestartMarker {
    path: PathBuf,
    nonce: String,
}

impl QuickRestartMarker {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn nonce(&self) -> &str {
        &self.nonce
    }
}

pub(crate) fn create_quick_restart_marker_for_attempt(
    runtime_root: &Path,
    version: &str,
    nonce: String,
    report: Option<&RestartReportContext>,
) -> Result<QuickRestartMarker, RestartMarkerCreateError> {
    create_quick_restart_marker_inner(runtime_root, version, nonce, report, |file, body| {
        file.write_all(body.as_bytes())?;
        file.flush()
    })
}

fn create_quick_restart_marker_inner(
    runtime_root: &Path,
    version: &str,
    nonce: String,
    report: Option<&RestartReportContext>,
    write_staging: impl FnOnce(&mut fs::File, &str) -> io::Result<()>,
) -> Result<QuickRestartMarker, RestartMarkerCreateError> {
    let path = runtime_root.join("restart_pending");
    let staging_path =
        runtime_root.join(format!(".restart_pending.publish.{}", uuid::Uuid::new_v4()));
    let mut body = format!(
        "nonce={nonce}\nsource={QUICK_RESTART_SOURCE}\nscope={QUICK_RESTART_SCOPE}\nversion={version}\nrequested_at={}\n",
        chrono::Utc::now().to_rfc3339()
    );

    if let Some(context) = report {
        use std::fmt::Write as _;
        let generation = crate::services::discord::runtime_store::process_generation();
        let turn = crate::services::discord::inflight::load_inflight_state_read_only(
            &context.provider,
            context.channel_id,
        )
        .filter(|row| {
            context
                .current_msg_id
                .is_none_or(|id| row.current_msg_id == id)
        })
        .and_then(|row| row.turn_nonce)
        .filter(|nonce| {
            nonce
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
        let _ = write!(
            body,
            "report_provider={}\nreport_channel={}\nreport_generation={generation}\nreport_message={}\nreport_turn={}\n",
            context.provider.as_str(),
            context.channel_id,
            context.current_msg_id.unwrap_or_default(),
            turn.as_deref().unwrap_or_default(),
        );
    }

    let mut staging = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staging_path)
        .map_err(RestartMarkerCreateError::Io)?;
    if let Err(error) = write_staging(&mut staging, &body) {
        let _ = fs::remove_file(&staging_path);
        return Err(RestartMarkerCreateError::Io(error));
    }
    drop(staging);

    match fs::hard_link(&staging_path, &path) {
        Ok(()) => {
            let _ = fs::remove_file(&staging_path);
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(&staging_path);
            let owner = RestartMarkerOwner::from_path(&path).unwrap_or(RestartMarkerOwner {
                nonce: None,
                source: None,
                scope: None,
            });
            return Err(RestartMarkerCreateError::AlreadyOwned(owner));
        }
        Err(error) => {
            let _ = fs::remove_file(&staging_path);
            return Err(RestartMarkerCreateError::Io(error));
        }
    }

    Ok(QuickRestartMarker {
        path,
        nonce: nonce.to_string(),
    })
}

fn marker_field(content: &str, name: &str) -> Option<String> {
    content.lines().find_map(|line| {
        line.strip_prefix(name)
            .and_then(|value| value.strip_prefix('='))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_restart_marker_contains_nonce_and_shell_protocol_fields() {
        let root = tempfile::tempdir().unwrap();
        let marker = create_quick_restart_marker_for_attempt(
            root.path(),
            "1.2.3",
            uuid::Uuid::new_v4().to_string(),
            None,
        )
        .unwrap();
        let content = fs::read_to_string(marker.path()).unwrap();

        let nonce = marker_field(&content, "nonce").expect("nonce line");
        assert!(uuid::Uuid::parse_str(&nonce).is_ok());
        assert_eq!(
            marker_field(&content, "source").as_deref(),
            Some("agentdesk-cli")
        );
        assert_eq!(marker_field(&content, "scope").as_deref(), Some("dcserver"));
        assert_eq!(marker_field(&content, "version").as_deref(), Some("1.2.3"));
    }

    #[test]
    fn quick_restart_marker_create_new_preserves_existing_owner() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("restart_pending");
        let existing = "nonce=owner-nonce\nsource=deploy-release\nscope=release\n";
        fs::write(&path, existing).unwrap();

        let result = create_quick_restart_marker_for_attempt(
            root.path(),
            "9.9.9",
            uuid::Uuid::new_v4().to_string(),
            None,
        );

        assert!(matches!(
            result,
            Err(RestartMarkerCreateError::AlreadyOwned(RestartMarkerOwner {
                nonce: Some(ref nonce),
                source: Some(ref source),
                scope: Some(ref scope),
            })) if nonce == "owner-nonce" && source == "deploy-release" && scope == "release"
        ));
        assert_eq!(fs::read_to_string(path).unwrap(), existing);
    }

    #[test]
    fn staging_write_failure_never_touches_canonical_marker() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("restart_pending");
        let existing = "nonce=owner-nonce\nsource=deploy-release\nscope=release\n";
        fs::write(&path, existing).unwrap();

        let result = create_quick_restart_marker_inner(
            root.path(),
            "9.9.9",
            uuid::Uuid::new_v4().to_string(),
            None,
            |file, body| {
                file.write_all(&body.as_bytes()[..body.len() / 2])?;
                Err(io::Error::other("injected staging write failure"))
            },
        );

        assert!(matches!(result, Err(RestartMarkerCreateError::Io(_))));
        assert_eq!(fs::read_to_string(path).unwrap(), existing);
        assert!(fs::read_dir(root.path()).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".restart_pending.publish.")
        }));
    }

    #[test]
    fn staging_publish_eexist_preserves_existing_owner() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("restart_pending");
        let existing = "nonce=owner-nonce\nsource=deploy-release\nscope=release\n";
        fs::write(&path, existing).unwrap();

        let result = create_quick_restart_marker_inner(
            root.path(),
            "9.9.9",
            uuid::Uuid::new_v4().to_string(),
            None,
            |file, body| {
                file.write_all(body.as_bytes())?;
                file.flush()
            },
        );

        assert!(matches!(
            result,
            Err(RestartMarkerCreateError::AlreadyOwned(RestartMarkerOwner {
                nonce: Some(ref nonce),
                source: Some(ref source),
                scope: Some(ref scope),
            })) if nonce == "owner-nonce" && source == "deploy-release" && scope == "release"
        ));
        assert_eq!(fs::read_to_string(path).unwrap(), existing);
    }
}

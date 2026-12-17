use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::shadow::capture::{FileMatch, file_identity, file_match};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(super) struct Decision {
    pub(super) source: Option<SourceId>,
    prior: Option<(String, Option<PathBuf>)>,
}

impl Decision {
    pub(super) fn resume(source: Option<SourceId>) -> Self {
        Self {
            source,
            prior: None,
        }
    }

    pub(super) fn lost(session: &str, path: Option<PathBuf>) -> Self {
        Self {
            source: None,
            prior: Some((session.to_owned(), path)),
        }
    }

    pub(super) fn verified(source: SourceId, offset: u64) -> Result<Self, String> {
        if !std::fs::metadata(&source.path).is_ok_and(|meta| {
            file_match(&source, file_identity(&meta)) == FileMatch::Exact && meta.len() >= offset
        }) {
            return Err("resume transcript shrank or changed identity before launch".into());
        }
        Ok(Self::resume(Some(source)))
    }

    pub(super) fn previous(&self) -> Option<(&str, Option<&Path>)> {
        self.prior
            .as_ref()
            .filter(|_| self.source.is_none())
            .map(|(id, path)| (id.as_str(), path.as_deref()))
    }
}

pub(super) fn operator_claude_cwd(source: &SourceId, cwd: &Path) -> std::io::Result<bool> {
    use crate::services::cluster::stream_relay::SourceFileIdentity;
    use std::io::{BufRead, BufReader, Read};
    let file = std::fs::File::open(&source.path)?;
    if SourceFileIdentity::from_open_file(&file)
        != (SourceFileIdentity::Unix {
            dev: source.dev,
            ino: source.ino,
        })
    {
        return Ok(false);
    }
    let mut reader = BufReader::new(file.take(1 << 20));
    let mut line = Vec::new();
    for _ in 0..64 {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 || line.last() != Some(&b'\n') {
            break;
        }
        let Ok(event) = serde_json::from_slice::<serde_json::Value>(&line) else {
            continue;
        };
        if event.get("sessionId").and_then(serde_json::Value::as_str) != Some(&source.session_id)
            || event
                .get("isSidechain")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
        {
            continue;
        }
        if let Some(path) = event.get("cwd").and_then(serde_json::Value::as_str) {
            return Ok(Path::new(path).canonicalize().ok().as_deref() == Some(cwd));
        }
    }
    Ok(false)
}

pub(super) fn approved_source(
    source: Option<SourceId>,
    renumbered: Option<&SourceId>,
) -> Result<Option<SourceId>, String> {
    if renumbered.is_some() && source.as_ref() != renumbered {
        return Err("resume transcript differs from the approved target".into());
    }
    Ok(source)
}

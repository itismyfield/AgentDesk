use crate::config::session_hosts::ChannelEndpoint;
use crate::db::dispatched_sessions::hosted_execution::record::{AdoptedSource, HostedExecution};
use crate::domain::host_observation::HostKind;
use crate::services::tui_o::shadow::{
    SourceId,
    capture::{SourceCapture, file_identity},
};
use std::path::{Path, PathBuf};

pub const EXTERNAL_OWNED: &str = "external_owned_session";

pub fn endpoint(record: &HostedExecution) -> Option<ChannelEndpoint> {
    let at = record.location.as_ref()?;
    Some(ChannelEndpoint {
        host: HostKind::from_persisted(&at.host)?,
        key: at.endpoint_config_key.clone(),
        execution_node: at.execution_node.clone(),
        socket_path: at.socket_addr.clone().into(),
        herdr_home: PathBuf::new(),
        herdr_session: at.named_session.clone(),
    })
}

pub fn pin_transcript(session_id: &str, path: &Path) -> std::io::Result<AdoptedSource> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let meta = crate::services::tui_o::shadow::capture::stat::file(&file)?;
    let mut boundary = meta.len();
    let mut block = vec![0; 64 * 1024];
    while boundary > 0 {
        let start = boundary.saturating_sub(block.len() as u64);
        let part = &mut block[..(boundary - start) as usize];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(part)?;
        if let Some(at) = part.iter().rposition(|byte| *byte == b'\n') {
            boundary = start + at as u64 + 1;
            break;
        }
        boundary = start;
    }
    let mut pinned = AdoptedSource {
        session_id: session_id.to_owned(),
        path: path.to_string_lossy().into_owned(),
        file: file_identity(&meta),
        delivery_start: boundary,
        prefix_hash: String::new(),
    };
    pinned.prefix_hash = SourceCapture::open(source_id(&pinned), boundary)?.prefix_hash();
    Ok(pinned)
}

pub fn source_id(pinned: &AdoptedSource) -> SourceId {
    SourceId {
        session_id: pinned.session_id.clone(),
        path: pinned.path.clone().into(),
        dev: pinned.file.0,
        ino: pinned.file.1,
    }
}

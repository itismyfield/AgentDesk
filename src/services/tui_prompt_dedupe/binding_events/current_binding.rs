use super::{BindingTarget, records_strict};
use std::path::PathBuf;

pub struct CurrentClaudeBound {
    pub seq: u64,
    pub session: String,
    pub path: PathBuf,
    pub file: Option<[u64; 2]>,
}

/// Finds this execution's latest binding and checks later events on the same owner.
/// Claude rejections are audit records. A subsequent binding supersedes the selected event.
pub fn current_claude_bound(
    channel: u64,
    owner: &str,
    nonce: &str,
) -> Result<Option<CurrentClaudeBound>, String> {
    let events = records_strict(channel)
        .map_err(|error| error.to_string())?
        .map_err(|error| format!("cold source binding history corrupt: {error:?}"))?;
    if events
        .iter()
        .any(|event| event.channel_id != channel || event.provider != "claude")
    {
        return Err("cold source binding history names another channel or provider".into());
    }
    let owned = events.iter().filter(|event| event.tmux_session == owner);
    let Some(mut bound) = owned
        .clone()
        .rev()
        .filter(|event| event.execution_nonce.as_deref() == Some(nonce))
        .find_map(|event| {
            let (session, path, file) = match &event.new {
                BindingTarget::Source(source) => (
                    source.session_id.clone(),
                    source.path.clone(),
                    Some([source.dev, source.ino]),
                ),
                BindingTarget::Pending {
                    payload_session_id,
                    payload_transcript_path,
                } => (
                    payload_session_id.clone(),
                    PathBuf::from(payload_transcript_path.as_deref().unwrap_or_default()),
                    None,
                ),
                _ => return None,
            };
            Some(CurrentClaudeBound {
                seq: event.seq,
                session,
                path,
                file,
            })
        })
    else {
        return Ok(None);
    };
    for event in owned.filter(|event| event.seq > bound.seq) {
        match &event.new {
            BindingTarget::Source(_) | BindingTarget::Pending { .. } => {
                return Err("cold source binding superseded".into());
            }
            BindingTarget::Resolved {
                pending_seq,
                source,
            } => {
                if event.execution_nonce.as_deref() != Some(nonce)
                    || *pending_seq != bound.seq
                    || bound.file.is_some()
                    || bound.session != source.session_id
                    || bound.path != source.path
                {
                    return Err("cold source resolution changed".into());
                }
                bound.file = Some([source.dev, source.ino]);
            }
            BindingTarget::Rejected { .. } => {}
        }
    }
    Ok(Some(bound))
}

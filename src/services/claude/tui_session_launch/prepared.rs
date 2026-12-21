//! Durable script preparation ends before the caller creates a pane.
use super::*;

/// A requested session whose transcript is gone, launched as a fresh session in its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::services::claude) struct FreshSubstitution {
    pub requested: String,
    pub substituted: String,
    pub missing_transcript: std::path::PathBuf,
}

/// The launch's native session: the requested one when its transcript exists, otherwise a fresh
/// one that names the session it replaced.
pub(in crate::services::claude) fn resolve(
    working_dir: &std::path::Path,
    requested_session_id: Option<&str>,
    claude_home: Option<&std::path::Path>,
) -> Result<(ClaudeTuiSessionResolution, Option<FreshSubstitution>), String> {
    use crate::services::claude_tui::transcript_tail::claude_transcript_path;
    let session_id = match requested_session_id {
        Some(sid) if is_valid_session_id(sid) => sid.to_string(),
        Some(_) => return Err("Invalid session ID format".to_string()),
        None => uuid::Uuid::new_v4().to_string(),
    };
    let transcript_path = claude_transcript_path(working_dir, &session_id, claude_home)?;
    if requested_session_id.is_none() || transcript_path.exists() {
        let resume = requested_session_id.is_some();
        let resolution = ClaudeTuiSessionResolution {
            session_id,
            transcript_path,
            resume,
        };
        return Ok((resolution, None));
    }
    let fresh = uuid::Uuid::new_v4().to_string();
    let resolution = ClaudeTuiSessionResolution {
        transcript_path: claude_transcript_path(working_dir, &fresh, claude_home)?,
        session_id: fresh.clone(),
        resume: false,
    };
    let substitution = FreshSubstitution {
        requested: session_id,
        substituted: fresh,
        missing_transcript: transcript_path,
    };
    Ok((resolution, Some(substitution)))
}

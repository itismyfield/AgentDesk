use super::*;
use crate::domain::session_identity::managed::{IDENTITY_ENV, ManagedIdentity};

pub(crate) fn require_managed(program: &OsStr, session: &str) -> Result<(), String> {
    validate_target(session).map_err(|e| e.to_string())?;
    if session.starts_with("AgentDesk-") {
        return Ok(());
    }
    let refused = || format!("NotSent(\"unverified tmux session owner: {session}\")");
    if is_blank_session_name(session) {
        return Err(refused());
    }
    let mut command = tmux_command(program).map_err(|_| refused())?;
    command.args([
        "show-environment",
        "-t",
        &format!("={session}"),
        IDENTITY_ENV,
    ]);
    let output = wait_for_tmux_output(command, Duration::from_secs(3), "tmux session identity")
        .map_err(|_| refused())?;
    let identity = output
        .status
        .success()
        .then(|| std::str::from_utf8(&output.stdout).ok())
        .flatten()
        .and_then(ManagedIdentity::decode_environment)
        .ok_or_else(refused)?;
    if identity.owner_scope != crate::services::session_identity_metadata::current_owner_scope()? {
        return Err(refused());
    }
    Ok(())
}

use super::*;

fn refused(message: &str) -> HookSessionUpsertError {
    conflict(SessionIdentityConflictKind::OwnershipMismatch, message)
}

pub fn same_physical_locator(left: &str, right: &str) -> bool {
    if left == right {
        return true;
    }
    use crate::domain::session_identity::SessionIdentity;
    match (SessionIdentity::parse(left), SessionIdentity::parse(right)) {
        (Some(left), Some(right)) => left.host == right.host && left.tmux_name == right.tmux_name,
        _ => false,
    }
}

pub(super) async fn alias_nonce_fence<'a>(
    tx: &mut Transaction<'_, Postgres>,
    target: &SessionEvidence,
    params: &HookSessionUpsert<'a>,
    is_alias: bool,
    terminal: Option<&'a str>,
) -> Result<Option<&'a str>, HookSessionUpsertError> {
    if is_alias && terminal.is_none() {
        if let Some(nonce) = params.turn_start_nonce {
            return Ok(Some(nonce));
        }
        let nonce: Option<String> =
            sqlx::query_scalar("SELECT active_turn_nonce FROM sessions WHERE id = $1")
                .bind(target.id)
                .fetch_one(&mut **tx)
                .await
                .map_err(database_error)?;
        if nonce.is_some() {
            return Err(refused("alias hook requires its expected actor nonce"));
        }
    }
    if !same_physical_locator(&target.session_key, params.session_key)
        && params.status.eq_ignore_ascii_case("turn_active")
    {
        return Err(refused("new execution requires explicit registration"));
    }
    Ok(terminal)
}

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

pub async fn register_channel_key_pg(
    pool: &PgPool,
    provider: &str,
    identity: CanonicalSessionIdentity<'_>,
    preferred: String,
) -> Result<String, HookSessionUpsertError> {
    let Some(current) =
        read_evidence(pool, Some(&preferred), Some(provider), Some(identity)).await?
    else {
        return Ok(preferred);
    };
    validate_target_identity(
        &current,
        provider,
        Some(identity.channel_id),
        Some(identity),
    )?;
    if !moved_terminal(&current.session_key, &preferred) {
        return Ok(current.session_key);
    }
    let mut tx = pool.begin().await.map_err(database_error)?;
    let (target, is_alias) = lock_target(&mut tx, &preferred, provider, Some(identity)).await?;
    let mut target = target
        .filter(|row| row.id == current.id && row.session_key == current.session_key)
        .ok_or_else(|| refused("session changed during registration"))?;
    validate_target_identity(&target, provider, Some(identity.channel_id), Some(identity))?;
    move_disconnected(&mut tx, &mut target, &preferred, is_alias).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(target.session_key)
}

pub(super) async fn move_disconnected(
    tx: &mut Transaction<'_, Postgres>,
    target: &mut SessionEvidence,
    key: &str,
    is_alias: bool,
) -> Result<(), HookSessionUpsertError> {
    if !target.movable || !moved_terminal(&target.session_key, key) {
        return Ok(());
    }
    if is_alias {
        sqlx::query("DELETE FROM session_key_aliases WHERE session_id = $1 AND session_key = $2")
            .bind(target.id)
            .bind(key)
            .execute(&mut **tx)
            .await
            .map_err(database_error)?;
    }
    sqlx::query(
        "UPDATE sessions SET session_key = $2, active_turn_nonce = NULL,
                 dispatched_origin_turn_nonce = NULL, closed_at = NULL WHERE id = $1",
    )
    .bind(target.id)
    .bind(key)
    .execute(&mut **tx)
    .await
    .map_err(classify_write_error)?;
    insert_alias(tx, &target.session_key, target.id).await?;
    key.clone_into(&mut target.session_key);
    Ok(())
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
        && crate::db::session_status::is_active_status(params.status)
    {
        return Err(refused("new execution requires explicit registration"));
    }
    Ok(terminal)
}

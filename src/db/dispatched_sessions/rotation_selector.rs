use sqlx::PgPool;

/// Moves the session row's provider selector to `new` only while it still names one of `left`,
/// so a cleared row or another chosen selector is not overwritten. Returns whether it moved.
pub async fn move_provider_selector_pg(
    pool: &PgPool,
    session_row_id: i64,
    left: &[String],
    new: &str,
) -> Result<bool, String> {
    sqlx::query(
        "UPDATE sessions
         SET claude_session_id = $2,
             raw_provider_session_id = $2,
             claude_session_id_recorded_at = NOW()
         WHERE id = $1
           AND claude_session_id = ANY($3::TEXT[])",
    )
    .bind(session_row_id)
    .bind(new)
    .bind(left)
    .execute(pool)
    .await
    .map(|result| result.rows_affected() > 0)
    .map_err(|error| format!("move session #{session_row_id} provider selector: {error}"))
}

pub(super) async fn set_selector(
    executor: impl sqlx::PgExecutor<'_>,
    session_row_id: i64,
    session: &str,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE sessions
         SET claude_session_id = $2, raw_provider_session_id = $2,
             claude_session_id_recorded_at = NOW()
         WHERE id = $1
           AND (claude_session_id, raw_provider_session_id) IS DISTINCT FROM ($2, $2)",
    )
    .bind(session_row_id)
    .bind(session)
    .execute(executor)
    .await
    .map(drop)
}

pub async fn store_provider_selector_pg(
    pool: &PgPool,
    session_key: &str,
    session: &str,
    channel_id: &str,
    started: chrono::DateTime<chrono::Utc>,
) -> Result<bool, String> {
    let failed =
        |error: sqlx::Error| format!("store session {session_key} provider selector: {error}");
    let (mut tx, _) = crate::db::session_transcripts::channel_clear_fence_tx(pool, channel_id)
        .await
        .map_err(|error| format!("lock provider selector clear fence: {error}"))?;
    let resolve = crate::db::dispatched_session_canonical_identity::read_resolved_row;
    let Some((id, _)) = resolve(&mut *tx, Some(session_key), None, None)
        .await
        .map_err(|error| format!("resolve provider selector locator: {error:?}"))?
    else {
        return Ok(false);
    };
    let cleared: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM channel_session_clear_boundaries
                        WHERE channel_id = $1 AND cleared_at >= $2)",
    )
    .bind(channel_id)
    .bind(started)
    .fetch_one(&mut *tx)
    .await
    .map_err(failed)?;
    if cleared {
        return Ok(false);
    }
    set_selector(&mut *tx, id, session).await.map_err(failed)?;
    tx.commit().await.map_err(failed)?;
    Ok(true)
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SelectorSnapshot {
    session_row_id: i64,
    provider: String,
    discord_token_hash: String,
    channel_id: String,
    clear_generation: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    bound_provider_session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_transcript: Option<(String, std::path::PathBuf)>,
    row: SelectorRow,
}

impl SelectorSnapshot {
    pub fn matches_scope(&self, provider: &str, token_hash: &str, channel_id: u64) -> bool {
        self.provider == provider
            && self.discord_token_hash == token_hash
            && self.channel_id == channel_id.to_string()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, sqlx::FromRow)]
struct SelectorRow {
    selector: Option<String>,
    raw_selector: Option<String>,
    recorded_at: Option<chrono::DateTime<chrono::Utc>>,
    hosted_execution: Option<serde_json::Value>,
    resume_fence: Option<serde_json::Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectorClear {
    Cleared,
    Changed,
    Superseded,
    Unconfirmed,
}

struct SelectorOwner<'a> {
    session_row_id: i64,
    provider: &'a str,
    discord_token_hash: &'a str,
    channel_id: &'a str,
}

impl SelectorOwner<'_> {
    fn hosted(
        &self,
        row: &SelectorRow,
    ) -> Option<Option<super::hosted_execution::HostedExecution>> {
        use super::hosted_execution::HostedRecord;
        match HostedRecord::decode(row.hosted_execution.as_ref()) {
            HostedRecord::Legacy => Some(None),
            HostedRecord::Known(record)
                if record.owner.provider == self.provider
                    && record.owner.discord_token_hash == self.discord_token_hash
                    && record.owner.channel_id == self.channel_id =>
            {
                Some(Some(*record))
            }
            _ => None,
        }
    }
}

async fn lock_selector(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    owner: &SelectorOwner<'_>,
) -> Result<Option<SelectorRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT claude_session_id AS selector,
                raw_provider_session_id AS raw_selector,
                claude_session_id_recorded_at AS recorded_at, hosted_execution,
                provider_resume_fence AS resume_fence
         FROM sessions
         WHERE id = $1 AND provider = $2 AND discord_token_hash = $3 AND channel_id = $4
           AND identity_kind = 'discord_channel'
         FOR UPDATE",
    )
    .bind(owner.session_row_id)
    .bind(owner.provider)
    .bind(owner.discord_token_hash)
    .bind(owner.channel_id)
    .fetch_optional(&mut **tx)
    .await
}

pub async fn capture_selector_pg(
    pool: &PgPool,
    session_row_id: i64,
    provider: &str,
    discord_token_hash: &str,
    channel_id: &str,
    expected_execution: Option<(&str, Option<&str>)>,
) -> Result<Option<SelectorSnapshot>, String> {
    if session_row_id <= 0
        || provider.trim().is_empty()
        || discord_token_hash.trim().is_empty()
        || channel_id.parse::<std::num::NonZeroU64>().is_err()
        || expected_execution.is_some_and(|(nonce, session)| {
            nonce.trim().is_empty() || session.is_some_and(|session| session.trim().is_empty())
        })
    {
        return Ok(None);
    }
    let owner = SelectorOwner {
        session_row_id,
        provider,
        discord_token_hash,
        channel_id,
    };
    let (mut tx, fence) = crate::db::session_transcripts::channel_clear_fence_tx(pool, channel_id)
        .await
        .map_err(|error| error.to_string())?;
    let row = lock_selector(&mut tx, &owner)
        .await
        .map_err(|error| format!("capture native selector: {error}"))?;
    tx.commit()
        .await
        .map_err(|error| format!("commit native selector capture: {error}"))?;
    Ok(row
        .filter(|row| {
            owner.hosted(row).is_some_and(|record| {
                record
                    .as_ref()
                    .map(|record| record.execution_nonce.as_str())
                    == expected_execution.map(|(nonce, _)| nonce)
            })
        })
        .map(|row| SelectorSnapshot {
            session_row_id,
            provider: provider.to_owned(),
            discord_token_hash: discord_token_hash.to_owned(),
            channel_id: channel_id.to_owned(),
            clear_generation: fence.generation,
            previous_transcript: None,
            bound_provider_session: expected_execution
                .and_then(|(_, session)| session)
                .map(str::to_owned),
            row,
        }))
}

pub async fn clear_selector_pg(
    pool: &PgPool,
    snapshot: &SelectorSnapshot,
    request: uuid::Uuid,
) -> Result<SelectorClear, String> {
    use SelectorClear::{Changed, Cleared, Superseded, Unconfirmed};
    let owner = SelectorOwner {
        session_row_id: snapshot.session_row_id,
        provider: &snapshot.provider,
        discord_token_hash: &snapshot.discord_token_hash,
        channel_id: &snapshot.channel_id,
    };
    if request.is_nil() || !matches!(owner.provider, "claude" | "codex") {
        return Ok(Unconfirmed);
    }
    let Some(expected) = owner.hosted(&snapshot.row) else {
        return Ok(Unconfirmed);
    };
    let bound_since = |current: &SelectorRow| {
        expected.as_ref().is_some_and(
            |host| matches!(owner.hosted(current), Some(Some(bound)) if host.bound_as(&bound)),
        )
    };
    let same_host = |current: &SelectorRow| {
        current.hosted_execution == snapshot.row.hosted_execution || bound_since(current)
    };
    let (mut tx, fence) =
        crate::db::session_transcripts::channel_clear_fence_tx(pool, owner.channel_id)
            .await
            .map_err(|error| error.to_string())?;
    let current = lock_selector(&mut tx, &owner)
        .await
        .map_err(|error| format!("lock native selector: {error}"))?;
    let observed = match current {
        Some(ref current)
            if same_host(current)
                && current.selector.is_none()
                && current.raw_selector.is_none()
                && current.recorded_at.is_none()
                && current.resume_fence.as_ref().is_some_and(|value| {
                    value["cause"] == "user_clear"
                        && value["token"]
                            .as_str()
                            .and_then(|token| uuid::Uuid::parse_str(token).ok())
                            == Some(request)
                }) =>
        {
            if fence.generation > snapshot.clear_generation {
                Cleared
            } else {
                Unconfirmed
            }
        }
        Some(current)
            if fence.generation == snapshot.clear_generation
                && same_host(&current)
                && current.resume_fence == snapshot.row.resume_fence
                && ((current.selector == snapshot.row.selector
                    && current.raw_selector == snapshot.row.raw_selector
                    && current.recorded_at == snapshot.row.recorded_at)
                    || (bound_since(&current) && current.selector == current.raw_selector)
                    || snapshot
                        .bound_provider_session
                        .as_deref()
                        .is_some_and(|bound| {
                            current.selector.as_deref() == Some(bound)
                                && current.raw_selector.as_deref() == Some(bound)
                        })) =>
        {
            let affected = sqlx::query(
                "UPDATE sessions
                 SET claude_session_id = NULL, raw_provider_session_id = NULL,
                     claude_session_id_recorded_at = NULL,
                     raw_provider_transcript_len_watermark = 0,
                     raw_provider_transcript_watermark_session_id = NULL,
                     raw_provider_transcript_growth_proven = FALSE,
                     provider_resume_fence = $2
                 WHERE id = $1",
            )
            .bind(owner.session_row_id)
            .bind(serde_json::json!({"token":request,"set_at":chrono::Utc::now(),"cause":"user_clear"}))
            .execute(&mut *tx)
            .await
            .map_err(|error| format!("clear exact native selector: {error}"))?
            .rows_affected();
            if affected != 1 {
                return Ok(Unconfirmed);
            }
            let previous_session = current
                .selector
                .as_deref()
                .filter(|id| uuid::Uuid::parse_str(id).is_ok())
                .map(
                    |session_id| crate::db::session_transcripts::PreviousProviderSession {
                        provider: owner.provider.to_owned(),
                        session_id: session_id.to_owned(),
                        path: snapshot
                            .previous_transcript
                            .as_ref()
                            .filter(|(id, _)| id == session_id)
                            .map(|(_, path)| path.clone()),
                    },
                );
            crate::db::session_transcripts::record_native_context_boundary_tx(
                &mut tx,
                owner.channel_id,
                request,
                previous_session,
            )
            .await
            .map_err(|error| error.to_string())?;
            Cleared
        }
        Some(current) => match owner.hosted(&current) {
            Some(Some(current))
                if expected.as_ref().is_some_and(|expected| {
                    current.owner == expected.owner
                        && current.execution_nonce != expected.execution_nonce
                }) =>
            {
                Superseded
            }
            Some(_) => Changed,
            None => Unconfirmed,
        },
        None => Unconfirmed,
    };
    tx.commit()
        .await
        .map_err(|error| format!("commit exact native selector clear: {error}"))?;
    Ok(observed)
}

pub async fn clear_absent_selector_pg(
    pool: &PgPool,
    provider: &str,
    token_hash: &str,
    channel_id: u64,
    request: uuid::Uuid,
) -> Result<bool, String> {
    if request.is_nil()
        || !matches!(provider, "claude" | "codex")
        || token_hash.trim().is_empty()
        || channel_id == 0
    {
        return Ok(false);
    }
    let channel = channel_id.to_string();
    let (mut tx, _) = crate::db::session_transcripts::channel_clear_fence_tx(pool, &channel)
        .await
        .map_err(|error| error.to_string())?;
    let previous = sqlx::query_scalar::<_, Option<String>>(
        "SELECT recent_context->>'native_clear_request' FROM channel_session_clear_boundaries WHERE channel_id = $1",
    )
    .bind(&channel)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|error| error.to_string())?
    .flatten();
    let occupied = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM sessions WHERE provider = $3
                    AND channel_id = $1 AND discord_token_hash = $2)",
    )
    .bind(&channel)
    .bind(token_hash)
    .bind(provider)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| error.to_string())?;
    if occupied {
        return Ok(false);
    }
    if previous.as_deref() == Some(request.to_string().as_str()) {
        return Ok(true);
    }
    crate::db::session_transcripts::record_native_context_boundary_tx(
        &mut tx, &channel, request, None,
    )
    .await
    .map_err(|error| error.to_string())?;
    tx.commit().await.map_err(|error| error.to_string())?;
    Ok(true)
}

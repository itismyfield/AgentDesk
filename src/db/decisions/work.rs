use super::requests::RequestRow;
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Transaction};

pub(crate) const WORK_TITLE: &str = "외부 요청 · Gemini";

pub(crate) fn digest(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

pub(crate) async fn target(
    tx: &mut Transaction<'_, Postgres>,
    owner: &str,
    agent: &str,
) -> sqlx::Result<Option<(u64, String)>> {
    if !allowed(owner, agent) {
        return Ok(None);
    }
    let bindings = crate::db::agents::load_agent_channel_bindings_on(&mut **tx, agent).await?;
    Ok(bindings.and_then(|bindings| {
        let resolve = crate::config::channel_snowflake;
        let channel = resolve(&bindings.primary_channel()?)
            .filter(|c| !crate::config::remote_agents::blocks_local(*c, None))?;
        let provider = bindings.provider_for_channel(|id| resolve(id) == Some(channel))?;
        Some((channel, provider.as_str().to_string()))
    }))
}

pub fn allowed(owner: &str, agent: &str) -> bool {
    crate::config::snapshot().is_some_and(|c| {
        c.remote_agents
            .inbound
            .get(owner)
            .is_some_and(|ids| ids.iter().any(|id| id == agent))
    })
}

pub fn input(text: &str) -> String {
    format!("[External: Gemini]\n[외부 원문 시작]\n{text}\n[외부 원문 끝]")
}

pub(super) async fn choose(
    tx: &mut Transaction<'_, Postgres>,
    request: &RequestRow,
    picks: Option<&[i16]>,
    text: &str,
) -> sqlx::Result<bool> {
    let start = match picks {
        Some([1]) if text == input(&request.context) => true,
        Some([2]) => false,
        _ => return Ok(false),
    };
    if start {
        let Some(owner) = &request.work_owner else {
            return Ok(false);
        };
        let Ok(Some((channel, provider))) = target(tx, owner, &request.agent_id).await else {
            return Ok(false);
        };
        if request.logical_channel_id != channel.to_string()
            || request.target_channel_id != request.logical_channel_id
            || request.work_provider.as_ref() != Some(&provider)
        {
            return Ok(false);
        }
    }
    let changed = sqlx::query("UPDATE remote_agent_requests w SET
        state=CASE WHEN $2 THEN 'progress' ELSE 'registration_failed' END,
        settled_at=CASE WHEN $2 THEN NULL ELSE clock_timestamp() END,
        terminal_digest=CASE WHEN $2 THEN NULL ELSE 'declined' END
        FROM decision_requests r WHERE w.work_decision=$1 AND r.request_id=$1 AND w.state='registered'
        AND w.deadline_at>clock_timestamp() AND r.expires_at>clock_timestamp()
        AND w.request_text=$3 AND w.input_digest=$4 AND r.payload_sha256=$4
        AND w.work_owner=$5 AND w.work_provider=$6 AND r.requester_agent_id=$7
        AND r.logical_channel_id=$8 AND r.target_channel_id=$8")
        .bind(request.request_id).bind(start).bind(&request.context).bind(digest(&request.context))
        .bind(&request.work_owner).bind(&request.work_provider).bind(&request.agent_id)
        .bind(&request.logical_channel_id).execute(&mut **tx).await?;
    Ok(changed.rows_affected() == 1)
}

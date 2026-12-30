use crate::config::{Config, runtime_config_optional};
use serde_json::json;
use sqlx::{Row, postgres::PgRow};

pub(super) fn peer_keywords<'a>(
    row: &PgRow,
    config: Option<&'a Config>,
    id: &str,
) -> Option<&'a Vec<String>> {
    let config = config?;
    let channel = row
        .try_get::<&str, _>("discord_channel_id")
        .ok()
        .and_then(|id| id.parse().ok());
    if config
        .secretary_scope(channel.unwrap_or_default(), Some(id))
        .is_some()
    {
        return None;
    }
    config
        .agents
        .iter()
        .find(|agent| agent.id == id)
        .filter(|agent| agent.peer_directory)
        .map(|agent| &agent.peer_keywords)
}

pub(super) async fn pick_agent(
    pool: &sqlx::PgPool,
    from: &str,
    input_text: String,
) -> Result<String, super::respond::Reply> {
    use super::respond::ok;
    use crate::services::agents::delegation::masked_text;
    use crate::services::decision_gate::{
        DecisionRequest, DecisionResult, DecisionValue, Feature, Question, Scope, installed,
    };
    let rows = crate::db::agent_read::list_agent_rows(pool)
        .await
        .map_err(|_| super::respond::pool_unavailable())?;
    let config = runtime_config_optional();
    let candidates: Vec<_> = rows
        .iter()
        .filter_map(|row| {
            let id = row.try_get::<&str, _>("id").ok()?;
            if id == from {
                return None;
            }
            Some((id, peer_keywords(row, config.as_ref(), id)?, row))
        })
        .collect();
    if candidates.is_empty() {
        return Ok(from.into());
    }
    let undecided = || {
        let peers: Vec<_> = candidates
            .iter()
            .map(|(id, keywords, row)| {
                let name = row
                    .try_get::<&str, _>("name_ko")
                    .or_else(|_| row.try_get("name"))
                    .unwrap_or(id);
                json!({"id":id, "name":name, "peer_keywords":keywords})
            })
            .collect();
        ok(json!({"ok":false,"reason":"undecided","candidates":peers}))
    };
    let gate = installed().ok_or_else(undecided)?;
    if masked_text(&input_text) != input_text {
        return Err(undecided());
    }
    let mut options = vec![
        ("none".into(), "특정 담당의 일이 아니거나 애매함".into()),
        (
            "unlisted".into(),
            "목록에 없는 이름을 불러 일을 시킴. 내용에 등장한 사람은 제외".into(),
        ),
    ];
    for (index, (_, fields, _)) in candidates.iter().enumerate() {
        let keywords = fields.join(", ");
        options.push((
            index.to_string(),
            if keywords.is_empty() {
                "분야 미지정".into()
            } else {
                masked_text(&keywords)
            },
        ));
    }
    let request = DecisionRequest {
        scope: Scope { feature: Feature::Api },
        template_version: "handoff-v1".into(),
        input_text,
        question: Question::Choice {
            instructions: "다른 이름을 불러 일을 맡기면 분야와 관계없이 unlisted. 이름을 부르지 않으면 한 분야에 분명히 맞을 때만 그 담당을 고르고 나머지는 none.".into(),
            options,
        },
    };
    let attempt = tokio::time::timeout(std::time::Duration::from_secs(3), gate.decide(&request))
        .await
        .map_err(|_| undecided())?;
    let DecisionResult::Answer {
        choice: DecisionValue::Choice(id),
        probabilities,
        ..
    } = attempt.result
    else {
        return Err(undecided());
    };
    match id.as_str() {
        "unlisted" => Err(ok(json!({"ok":false,"reason":"unlisted"}))),
        "none" => Ok(from.into()),
        _ if probabilities[&id] <= 0.6 => Ok(from.into()),
        _ => id
            .parse::<usize>()
            .ok()
            .and_then(|index| candidates.get(index))
            .map(|(id, _, _)| (*id).to_owned())
            .ok_or_else(undecided),
    }
}

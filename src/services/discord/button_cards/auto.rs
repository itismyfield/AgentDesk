use super::*;
use regex::Regex;
use std::sync::LazyLock;
use tokio::time::{Duration, timeout};

fn work(agent: &str) -> bool {
    matches!(
        agent,
        "adk-dashboard" | "project-agentdesk" | "project-agentmanager" | "mobile-dive" | "wtfw"
    ) || agent.starts_with("ch-") && !agent.ends_with("-reviewer")
}

static MARKUP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?ms)^\s*>>> .*|^\s*>[^\n]*|```.*?(?:```|\z)|~~~.*?(?:~~~|\z)|`[^`\n]*`").unwrap()
});
static ASK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:[?？]|까요|나요|습니까|어느 쪽|(?:골라|선택해|정해)\s*주세요|번호로 알려)")
        .unwrap()
});
static ITEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d+)[.)]\s+(.+)$").unwrap());

pub(super) fn candidate(text: &str) -> bool {
    if text.contains("승인") || text.contains("결정 포럼") || text.contains("discord.com/channels/")
    {
        return false;
    }
    let plain = MARKUP.replace_all(text, "");
    plain
        .lines()
        .rev()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !ITEM.is_match(s))
        .take(2)
        .any(|s| ASK.is_match(s))
}

fn numbered(text: &str) -> Option<Vec<String>> {
    let plain = MARKUP.replace_all(text, "");
    let mut answers = Vec::new();
    let mut ended = false;
    for line in plain.lines().map(str::trim) {
        if let Some(item) = ITEM.captures(line) {
            let label = item[2].trim();
            if ended
                || item[1].parse::<usize>().ok()? != answers.len() + 1
                || label.ends_with('…')
                || label.ends_with("...")
                || answers.iter().any(|x| x == label)
            {
                return None;
            }
            answers.push(label.to_owned());
        } else if !answers.is_empty() && !line.is_empty() {
            ended = true;
        }
    }
    (2..=5).contains(&answers.len()).then_some(answers)
}

pub(super) async fn classify(
    agent: &str,
    text: &str,
    decide: impl AsyncFnOnce(&Value) -> Result<Value, String>,
) -> Option<Vec<String>> {
    let yes_no = || vec!["네".to_owned(), "아니요".to_owned()];
    if !work(agent) {
        static DANGER: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new("어느|어떤|어떻게|언제|어디|무엇|얼마|몇 |삭제|지우|지울|지워|없애|제거|비우|버리|결제|주문|구매|송금|보내|보낼|보냅|발송|외부|공개|게시|업로드|올리|올릴").unwrap()
        });
        static SINGLE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?:할까요|맞나요|될까요|볼까요|드릴까요|괜찮나요|좋을까요)[?？]?$")
                .unwrap()
        });
        return (SINGLE.is_match(text.trim())
            && !DANGER.is_match(text)
            && text.matches(['?', '？']).count() <= 1
            && numbered(text).is_none())
        .then(yes_no);
    }
    let body = json!({"format":"choice","state":text,
    "question":"이 답을 받은 사용자가 지금 어떻게 답하면 되는가?","options":[
        ["예아니오","마지막에 사용자에게 그대로 진행할지 말지, 예나 아니오로 답할 수 있는 것을 하나만 묻는다. 번호 목록이 있어도 그것이 고를 후보가 아니라 이유, 할 일, 기준이면 여기다"],
        ["목록","답 안에 적힌 둘 이상의 후보 가운데 하나를 고르라고 묻는다"],
        ["직접","사용자가 글로 써야 답할 수 있거나, 서로 다른 것을 여러 개 묻는다"],
        ["없음","지금 답을 구하는 물음이 없다. 스스로 묻고 답한 글, 다른 곳에서 기다리는 답을 알리는 글도 여기다"],
        ["되돌리기 어려운 승인","지우기, 결제와 주문, 밖으로 보내기(메일 발송 포함), 외부 공개 중 하나를 허락할지 묻는다. 본문에 적고 이대로 할까요로 끝나도 다른 선택지보다 우선한다. 배포, 진행, 전달만 묻는 것은 제외한다"]
    ]});
    let result = timeout(Duration::from_millis(1500), decide(&body))
        .await
        .ok()?
        .ok()?;
    let answer = result["answer"].as_str()?;
    if result["probabilities"][answer].as_f64()? < 0.6 {
        return None;
    }
    match answer {
        "예아니오" => Some(yes_no()),
        "목록" => numbered(text),
        _ => None,
    }
}

use crate::db::postgres::shared_config::{Setting, advance_kv_meta_time};
use crate::services::cluster::intake_router_hook::owner_record::output::Scope;
use chrono::{DateTime, Utc};

pub(super) fn token(id: u64) -> String {
    format!("a1157e12a1157e12{id:016x}")
}

pub(in crate::services::chat) async fn advance(
    pool: &PgPool,
    channel: u64,
    start: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let key = channel.to_string();
    if advance_kv_meta_time(
        &mut *tx,
        Setting("answer_cutoff", &key),
        &start.to_rfc3339(),
    )
    .await?
    {
        sqlx::query("UPDATE discord_chat_cards SET status='closed',revision=revision+(revision>0)::int
            WHERE channel_id=$1 AND card_token LIKE 'a1157e12a1157e12%' AND status='active'
            AND delivery_state='idle' AND (snapshot#>>'{createSurface,dataModel,start}')::timestamptz<$2")
            .bind(channel as i64).bind(start).execute(&mut *tx).await?;
    }
    tx.commit().await
}

pub(super) async fn free(
    scope: &Scope,
    channel: u64,
    parent: u64,
    agent: &str,
    start: DateTime<Utc>,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT NOT EXISTS(
        SELECT FROM discord_chat_cards c WHERE c.channel_id=$1 AND c.agent_id=$2 AND c.created_at>=$3
        AND c.card_token NOT LIKE 'a1157e12a1157e12%' AND EXISTS (
          SELECT FROM jsonb_array_elements(c.snapshot#>'{createSurface,components}') AS e
          WHERE e->>'component' IN ('Button','LinkButton','Select','ChoicePicker','Overflow','Modal')))
        AND NOT EXISTS(SELECT FROM decision_requests WHERE requester_agent_id=$2 AND logical_channel_id=$4
          AND target_channel_id=$1::bigint::text AND created_at>=$3)
        AND NOT EXISTS(SELECT FROM kv_meta WHERE setting_name='session_choice'
          AND value::jsonb->>'channel'=$1::bigint::text AND value::jsonb->>'provider'=$5
          AND value::jsonb->>'state'<>'closed')
        AND NOT EXISTS(SELECT FROM kv_meta WHERE setting_name='answer_cutoff'
          AND scope_key=$1::bigint::text AND value::timestamptz>$3)
        AND NOT EXISTS(SELECT FROM intake_session_owners WHERE raw_channel_id=$1::bigint::text
          AND provider=$5 AND status='active' AND (owner_instance_id,generation) IS DISTINCT FROM ($6::text,$7::bigint))")
        .bind(channel as i64).bind(agent).bind(start).bind(parent.to_string()).bind(&scope.provider)
        .bind(scope.execution.as_ref().map(|x| &x.0)).bind(scope.execution.as_ref().map(|x| x.1))
        .fetch_one(&scope.pool).await
}

pub(super) fn snapshot(answers: &[String], start: DateTime<Utc>) -> Value {
    let mut nodes = vec![json!({"id":"root","component":"Row","children":
        (0..answers.len()).map(|i| format!("b{i}")).collect::<Vec<_>>()})];
    for (i, text) in answers.iter().enumerate() {
        let label = if text.encode_utf16().count() > 80 {
            (i + 1).to_string()
        } else {
            text.clone()
        };
        nodes.push(
            json!({"id":format!("b{i}"),"component":"Button","child":format!("t{i}"),
            "action":{"event":{"name":"answer"}}}),
        );
        nodes.push(json!({"id":format!("t{i}"),"component":"Text","text":label}));
    }
    json!({"version":"1.0","createSurface":{"catalogId":super::super::a2ui::CATALOG,
        "surfaceId":"answer","oneShot":true,"dataModel":{"start":start,"answers":answers},"components":nodes}})
}

pub(in crate::services::chat) fn observe(
    scope: Scope,
    http: Arc<Http>,
    channel: u64,
    start_ms: i64,
    posted: Option<(u64, &str)>,
) {
    let Some(start) = DateTime::from_timestamp_millis(start_ms) else {
        return;
    };
    let posted = posted.map(|(message, text)| (message, text.to_owned()));
    tokio::spawn(async move {
        if let Err(error) = attach(scope, &http, channel, start, posted).await {
            tracing::warn!(channel,%error,"answer buttons skipped");
        }
    });
}

pub(super) async fn attach(
    scope: Scope,
    http: &Arc<Http>,
    channel: u64,
    start: DateTime<Utc>,
    posted: Option<(u64, String)>,
) -> Result<(), Error> {
    let pool = &scope.pool;
    advance(pool, channel, start).await?;
    let Some((message, text)) = posted.filter(|(_, t)| candidate(t)) else {
        return Ok(());
    };
    let id = ChannelId::new(channel);
    let parent = match session_runtime::known_thread_parent(id) {
        Some(parent) => parent.into(),
        None if binding(id).is_some() => id,
        None => session_runtime::checked_thread_parent(&turn_io(http), id)
            .await
            .map_err(|_| "thread lookup failed")?
            .ok_or("unknown thread")?,
    };
    let (agent, provider) = binding(parent).ok_or("unbound answer")?;
    let available = || free(&scope, channel, parent.get(), &agent, start);
    let token = token(message);
    if provider.as_str() != scope.provider
        || MessageId::new(message).created_at() < Utc::now() - chrono::Duration::hours(24)
        || !available().await?
        || !cards::publish(
            pool,
            &token,
            (channel, (parent != id).then_some(parent.get()), message),
            (&agent, provider.as_str()),
            snapshot(&[], start),
        )
        .await?
    {
        return Ok(());
    }
    if let Some(answers) = classify(&agent, &text, super::super::local_api::answer_choice).await
        && available().await?
        && binding(parent) == Some((agent, provider))
    {
        let card = snapshot(&answers, start);
        Surface::publication(&card)?.card(&token, 1, Phase::Live)?;
        let changed = sqlx::query(
            "UPDATE discord_chat_cards SET revision=1,snapshot=$2
            WHERE card_token=$1 AND status='active' AND revision=0",
        )
        .bind(&token)
        .bind(card)
        .execute(pool)
        .await?;
        if changed.rows_affected() == 1 {
            resume(pool, http, &token, &Default::default()).await?;
        }
    }
    Ok(())
}

use crate::services::agents::input_result::{self, InputResult, OriginChannel};
use crate::services::discord::Error;
use sqlx::PgPool;

fn local_link(text: &str, sensitive: &regex::Regex) -> bool {
    static LINKS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?i)https?://[^\s/\\?#<>"'(),]+"#).unwrap()
    });
    LINKS
        .find_iter(text)
        .filter_map(|link| url::Url::parse(link.as_str()).ok())
        .any(|url| url.host_str().is_some_and(|host| sensitive.is_match(host)))
}

fn public(text: &str) -> bool {
    static SENSITIVE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"(?i)(?:^|[^a-z0-9_./\\-])(?:",
            r"/(?:users|home|private|tmp|var|etc|opt|usr|volumes|root|bin|sbin|lib64?|proc|dev|run|mnt|media|srv|sys|boot|applications|system|library|data|workspace|~)(?:$|[^a-z0-9_.-])",
            r"|(?:~[\w.-]*|\.[\w.-]*|assets|crates|dashboard|docs|examples|fuzz|migrations|native|prompts|scripts|sidecars|skills|src|tests|target)[/\\]",
            r"|[a-z]:[/\\]|\\\\[^\\\s]+\\|file:/)",
            r"|(?:^|[^\w.:/\\-])//[^/\s]+/",
            r"|(?:localhost|[\w.-]+\.(?:local|internal|lan))(?:$|[^a-z0-9_-])",
            r"|(?:^|[^0-9])(?:(?:0|10|127)\.\d{1,3}|192\.168|169\.254|172\.(?:1[6-9]|2\d|3[01])|100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7]))(?:\.\d{1,3}){2}(?:$|\D)",
            r"|\[::\]|::(?:0{0,3}1(?:$|[^0-9a-f])|ffff:)|(?:^|[^a-f0-9])(?:f[cd][a-f0-9]{2}|fe[89ab][a-f0-9]|0{1,4}(?::0{1,4}){6}):",
            r"|<[@#][!&]?\d+>|@(?:everyone|here)\b|\d{12}|[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}",
            r"|[\p{C}&&[^\n\t]]",
        )).unwrap()
    });
    if text.trim().is_empty()
        || text.len() > 32768
        || text.encode_utf16().count() > 8000
        || crate::utils::redact::redact_known_secrets(text) != text
        || SENSITIVE.is_match(text)
        || local_link(text, &SENSITIVE)
    {
        return false;
    }
    let body = text.to_lowercase();
    crate::config::snapshot().is_some_and(|cfg| {
        cfg.agents
            .iter()
            .flat_map(|a| a.channels.iter())
            .all(|(_, c)| {
                c.all_names()
                    .into_iter()
                    .filter(|name| !name.is_empty())
                    .all(|name| !body.contains(&name.to_lowercase()))
            })
    })
}

async fn only_origin(pool: &PgPool, turn: &str, origin: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT coalesce(bool_and(consumed_origin_ids = ARRAY[$2]::text[]),false)
         FROM (SELECT consumed_origin_ids FROM turns WHERE turn_id=$1
               UNION ALL SELECT consumed_origin_ids FROM turns_archive WHERE turn_id=$1) receipts",
    )
    .bind(turn)
    .bind(origin)
    .fetch_one(pool)
    .await
}

pub async fn settle(pool: &PgPool) -> Result<(), Error> {
    use adk_runtime::services::remote_agent_mailbox::work;
    let Some((decision, agent, channel, provider, origin, attempt)) = work::pending(pool).await?
    else {
        return Ok(());
    };
    let Some(origin) = origin else {
        let mut tx = pool.begin().await?;
        use crate::db::decisions::discussion::{Ending, end_if_decided};
        let state = match end_if_decided(&mut tx, decision).await? {
            Some(Ending::Expired) => "timed_out",
            Some(Ending::PostFailed | Ending::Closed) => "registration_failed",
            _ => return Ok(()),
        };
        work::close(&mut tx, decision, state).await?;
        tx.commit().await?;
        return Ok(());
    };
    if attempt.as_deref() == Some("not_started") {
        if let Some(request) = crate::db::decisions::requests::load(pool, decision).await?
            && super::runtime::registered(pool, &request).await?.is_none()
            && crate::db::decisions::fail_unstarted_selection(pool, decision).await?
        {
            work::finish(pool, decision, None).await?;
        }
        return Ok(());
    }
    let target = OriginChannel {
        channel_id: channel.parse()?,
        provider: provider.clone(),
    };
    let primary = crate::services::discord::decision_drain::message_of(target.channel_id, &origin);
    let turn = crate::db::turns::discord_turn_id(target.channel_id, primary);
    let answer = match input_result::lookup(pool, &agent, &origin, &[target]).await? {
        Some(InputResult::Terminal(receipt))
            if receipt.turn_id == turn
                && receipt.channel_id == channel
                && receipt.provider.as_ref() == Some(&provider)
                && only_origin(pool, &turn, &origin).await? =>
        {
            let details = input_result::terminal_details(pool, &receipt, &agent).await?;
            if input_result::awaits_record(&receipt, &details) {
                return Ok(());
            }
            details
                .answer
                .filter(|a| details.status == "success" && public(&a.text))
                .map(|a| a.text)
        }
        Some(InputResult::Terminal(_) | InputResult::Retained(_)) => None,
        None if matches!(attempt.as_deref(), Some("failed" | "unknown_closed")) => None,
        _ => return Ok(()),
    };
    work::finish(pool, decision, answer).await?;
    Ok(())
}

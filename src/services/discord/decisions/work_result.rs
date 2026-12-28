use crate::services::agents::input_result::{self, InputResult, OriginChannel};
use crate::services::discord::Error;
use sqlx::PgPool;

fn public(text: &str) -> bool {
    static SENSITIVE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"(?i)(?:^|[^\w./\\])(?:/[^/\s]|~[\w.-]*[/\\]|\.{1,2}[/\\]|[a-z]:[/\\]|\\\\[^\\\s]+\\|file:/)",
            r"|(?:^|[^\w.:/\\-])(?://[^/\s]+/|(?:[\w.-]+[/\\])+[\w.-]+\.[a-z])",
            r"|<[@#][!&]?\d+>|@(?:everyone|here)\b|\d{12}|[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}",
            r"|[\p{C}&&[^\n\t]]",
        )).unwrap()
    });
    if text.trim().is_empty()
        || text.len() > 32768
        || text.encode_utf16().count() > 8000
        || crate::utils::redact::redact_known_secrets(text) != text
        || SENSITIVE.is_match(text)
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

pub(super) async fn settle(pool: &PgPool) -> Result<(), Error> {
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
    let answer = match input_result::lookup(pool, &agent, &origin, &[target]).await? {
        Some(InputResult::Terminal(receipt))
            if receipt.channel_id == channel && receipt.provider.as_ref() == Some(&provider) =>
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

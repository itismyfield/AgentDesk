use crate::services::agents::input_result::{self, InputResult, OriginChannel};
use crate::services::discord::Error;
use sqlx::PgPool;

fn public(text: &str) -> bool {
    let sensitive=regex::Regex::new(
        r"[/\\#@]|\d{12}|\b[\w-]+\.[a-zA-Z]{1,12}\b|\b[0-9a-fA-F]{8}-[0-9a-fA-F-]{27}\b|[\p{C}&&[^\n\t]]",
    ).unwrap();
    if text.trim().is_empty()
        || text.len() > 32768
        || text.encode_utf16().count() > 8000
        || crate::utils::redact::redact_known_secrets(text) != text
        || text.trim_start().starts_with(['{', '['])
        || sensitive.is_match(text)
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
        None if attempt.as_deref() == Some("failed") => None,
        _ => return Ok(()),
    };
    work::finish(pool, decision, answer).await?;
    Ok(())
}

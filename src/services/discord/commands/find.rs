use adk_runtime::services::transcript_view::{
    TranscriptHit, TranscriptSearch, TranscriptSearchPage, search_transcripts_pg,
    searchable_agents_pg, transcript_search_deadline,
};
use chrono::{DateTime, Utc};
use poise::{CreateReply, serenity_prelude as serenity};
use tokio::time::timeout_at;

use super::super::{Error, check_owner, formatting::Context};
use crate::db::dashboard_users;
use crate::services::chat::formatting::text_reply;
use crate::services::chat::ids;

const SHOWN: usize = 5;
const SENTENCE_LETTERS: usize = 80;
const LETTERS_BEFORE_MATCH: usize = 30;

#[derive(Debug, Clone, Copy, Default, poise::ChoiceParameter)]
enum FindPeriod {
    #[name = "최근 7일"]
    Week,
    #[name = "최근 30일"]
    Month,
    #[default]
    #[name = "최근 90일"]
    Quarter,
}

impl FindPeriod {
    fn from(self) -> DateTime<Utc> {
        let days = match self {
            Self::Week => 7,
            Self::Month => 30,
            Self::Quarter => 90,
        };
        Utc::now() - chrono::Duration::days(days)
    }
}

async fn may_read_conversations(ctx: Context<'_>, pool: &sqlx::PgPool) -> Result<bool, Error> {
    let user = ids::user_id(ctx.author().id);
    if check_owner(user, &ctx.data().shared).await {
        return Ok(true);
    }
    let id = user.get().to_string();
    let users = dashboard_users::list(pool).await?;
    Ok(users
        .iter()
        .any(|known| known.discord_user_id.as_deref() == Some(id.as_str())))
}

async fn autocomplete_agent<'a>(
    ctx: Context<'a>,
    partial: &'a str,
) -> serenity::CreateAutocompleteResponse {
    super::autocomplete::complete(ctx, partial, async {
        let Some(pool) = ctx.data().shared.pg_pool.as_ref() else {
            return Vec::new();
        };
        if !super::autocomplete::authorized(ctx).await
            || !may_read_conversations(ctx, pool).await.unwrap_or(false)
        {
            return Vec::new();
        }
        let agents = searchable_agents_pg(pool).await.unwrap_or_default();
        agents.into_iter().map(|(id, name)| (name, id)).collect()
    })
    .await
}

fn plain(letters: &[char]) -> String {
    let mut text = String::new();
    for &letter in letters {
        if letter.is_whitespace() {
            text.push(' ');
            continue;
        }
        if letter.is_ascii_punctuation() {
            text.push('\\');
        }
        text.push(letter);
    }
    text
}

fn sentence(hit: &TranscriptHit) -> String {
    let letters: Vec<char> = hit.sentence.chars().collect();
    let start = (hit.match_start as usize).min(letters.len());
    let end = (start + hit.match_length as usize).min(letters.len());
    let first = start.saturating_sub(LETTERS_BEFORE_MATCH);
    let last = (first + SENTENCE_LETTERS).clamp(start, letters.len());
    let end = end.min(last);
    format!(
        "{}**{}**{}",
        plain(&letters[first..start]),
        plain(&letters[start..end]),
        plain(&letters[end..last])
    )
}

fn answer(page: &TranscriptSearchPage) -> String {
    let unfinished = page.next_before.is_some();
    let mut lines: Vec<String> = page
        .results
        .iter()
        .map(|hit| {
            let at = DateTime::parse_from_rfc3339(&hit.created_at).map_or_else(
                |_| String::new(),
                |at| format!(" · <t:{}:f>", at.timestamp()),
            );
            let link = hit
                .discord_url
                .as_ref()
                .map_or_else(String::new, |url| format!(" · [원래 글](<{url}>)"));
            let name: Vec<char> = hit.agent_name.chars().take(40).collect();
            format!("**{}**{at}{link}\n> {}", plain(&name), sentence(hit))
        })
        .collect();
    match (page.results.is_empty(), unfinished) {
        (true, false) => lines.push("맞는 대화가 없어요.".into()),
        (true, true) => lines.push(
            "아직 다 찾지 못했어요. 기간이나 에이전트를 좁히거나 대시보드에서 더 찾아 주세요."
                .into(),
        ),
        (false, true) => lines.push("-# 더 있을 수 있어요. 대시보드에서 더 찾을 수 있어요.".into()),
        (false, false) => {}
    }
    lines.join("\n")
}

fn chosen_agent(mut agents: Vec<(String, String)>, asked: &str) -> Option<String> {
    let place = agents.iter().position(|(id, _)| id == asked).or_else(|| {
        let named = |(_, name): &(String, String)| name.eq_ignore_ascii_case(asked);
        agents.iter().position(named)
    })?;
    Some(agents.swap_remove(place).0)
}

async fn find(
    ctx: Context<'_>,
    word: &str,
    agent: Option<&str>,
    period: FindPeriod,
) -> Result<String, Error> {
    let Some(pool) = ctx.data().shared.pg_pool.as_ref() else {
        return Ok("대화 기록을 읽을 수 없어요.".into());
    };
    let deadline = transcript_search_deadline();
    if !timeout_at(deadline, may_read_conversations(ctx, pool)).await?? {
        return Ok("대시보드 사용자로 등록된 사람만 대화를 찾을 수 있어요.".into());
    }
    if word.trim().is_empty() {
        return Ok("찾을 낱말을 적어 주세요.".into());
    }
    let agent = match agent.map(str::trim).filter(|agent| !agent.is_empty()) {
        None => None,
        Some(asked) => {
            let agents = timeout_at(deadline, searchable_agents_pg(pool)).await??;
            let Some(id) = chosen_agent(agents, asked) else {
                return Ok("그 에이전트를 찾지 못했어요. 목록에서 골라 주세요.".into());
            };
            Some(id)
        }
    };
    let guild = ctx.guild_id().map(|guild| guild.to_string());
    let page = search_transcripts_pg(
        pool,
        TranscriptSearch {
            q: word,
            agent_id: agent.as_deref(),
            from: Some(period.from()),
            until: None,
            before: None,
            limit: SHOWN,
            deadline,
        },
        guild.as_deref(),
    )
    .await?;
    Ok(answer(&page))
}

#[doc = "에이전트들과 나눈 최근 90일의 대화에서 낱말을 찾아요. 결과는 나에게만 보여요"]
#[poise::command(slash_command, rename = "find")]
pub(in crate::services::chat) async fn cmd_find(
    ctx: Context<'_>,
    #[description = "찾을 낱말 (일부만 적어도 돼요)"] word: String,
    #[description = "이 에이전트의 대화에서만 찾기"]
    #[autocomplete = "autocomplete_agent"]
    agent: Option<String>,
    #[description = "찾을 기간 (생략하면 최근 90일)"] period: Option<FindPeriod>,
) -> Result<(), Error> {
    authorize_command!(ctx, "/find");
    ctx.defer_ephemeral().await?;
    let text = match find(ctx, &word, agent.as_deref(), period.unwrap_or_default()).await {
        Ok(text) => text,
        Err(error) => {
            tracing::warn!(%error, "conversation search failed");
            "대화를 찾지 못했어요. 잠시 뒤 다시 해 주세요.".into()
        }
    };
    text_reply::send(ctx, CreateReply::default().content(text).ephemeral(true)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chosen_id_wins_over_another_agents_name() {
        let agents = [("one", "Ada"), ("ada", "Zoe")].map(|(id, name)| (id.into(), name.into()));
        assert_eq!(chosen_agent(agents.to_vec(), "ada").as_deref(), Some("ada"));
        assert_eq!(chosen_agent(agents.to_vec(), "ZOE").as_deref(), Some("ada"));
    }

    #[test]
    fn five_punctuated_results_fit_one_discord_message() {
        let post = "9".repeat(20);
        let hit = || TranscriptHit {
            agent_id: "ada".into(),
            agent_name: "*".repeat(60),
            channel_id: None,
            turn_id: "turn".into(),
            created_at: "2027-01-01T00:00:00Z".into(),
            sentence: "{".repeat(400),
            match_start: 200,
            match_length: 2,
            open_before: String::new(),
            discord_url: Some(format!("https://discord.com/channels/{post}/{post}/{post}")),
        };
        let mut page = TranscriptSearchPage {
            results: (0..SHOWN).map(|_| hit()).collect(),
            next_before: Some("more".into()),
            searched_to: "2027-01-01T00:00:00Z".into(),
        };
        let length = answer(&page).encode_utf16().count();
        assert!(length <= 2000, "{length}");
        page.results.truncate(2);
        page.results[0].discord_url = None;
        let text = answer(&page);
        assert_eq!(text.matches("\n> ").count(), 2, "{text}");
        assert_eq!(text.matches("[원래 글]").count(), 1, "{text}");
    }
}

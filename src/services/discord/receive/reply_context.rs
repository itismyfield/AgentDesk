use super::*;
use crate::services::chat::http::message_text;
use crate::services::chat::outbound::bot_http;
use crate::services::chat::outbound::bot_http::RuntimeHttpCache;
use crate::services::chat::shared_state::{HistoryFloor, PortFuture};
use adk_runtime::services::discord_http::admitted;
use poise::serenity_prelude::http::{LightMethod, Request, Route};

pub(in crate::services::chat) async fn build_reply_context(
    http: &serenity::Http,
    pool: Option<&sqlx::PgPool>,
    channel_id: ChannelId,
    new_message: &serenity::Message,
) -> Option<String> {
    let target = new_message
        .message_reference
        .as_ref()?
        .message_id
        .or_else(|| new_message.referenced_message.as_ref().map(|m| m.id))?;
    let floor = match HistoryFloor::load(pool, channel_id.get()).await {
        Ok(floor) => floor,
        Err(error) => {
            tracing::warn!(%channel_id, %error, "reply clear boundary unavailable");
            return Some("[대화 초기화 여부를 확인할 수 없어 답글의 원문을 싣지 않았다.]".into());
        }
    };
    let original = new_message
        .referenced_message
        .as_deref()
        .filter(|m| m.id == target);
    if target.get() <= floor.human || original.is_some_and(|m| !floor.selected(m)) {
        return Some("[지운 대화의 글에 단 답글이라 내용을 싣지 않았다.]".into());
    }
    let ref_msg = original?;
    let history = Span::start(new_message.id.get(), "reply_history_http");
    let page = serenity::GetMessages::new().before(ref_msg.id).limit(4);
    let preceding = admitted(ids::sdk_channel(channel_id).messages(http, page)).await;
    history.finish(if preceding.is_ok() {
        "read"
    } else {
        "unavailable"
    });
    let preceding = preceding.unwrap_or_default();
    let preceding = preceding
        .iter()
        .filter(|m| floor.allows(m))
        .map(|m| (m.author.name.as_str(), message_text(m)))
        .collect::<Vec<_>>();
    message_context(ref_msg, &preceding)
}

pub(in crate::services::chat) fn thread_starter(
    cache: &RuntimeHttpCache,
    (parent, thread, message, floor): (ChannelId, ChannelId, MessageId, HistoryFloor),
) -> PortFuture<'_, Option<String>> {
    Box::pin(async move {
        let http = bot_http::bot(cache)?;
        let messages = bot_http::context(cache).map(|ctx| &ctx.cache);
        thread_starter_context(&http, messages, parent, thread, message, floor).await
    })
}

async fn thread_starter_context(
    http: &serenity::Http,
    cache: Option<&Arc<serenity::Cache>>,
    parent: ChannelId,
    thread: ChannelId,
    user_message: MessageId,
    floor: HistoryFloor,
) -> Option<String> {
    let starter = MessageId::new(thread.get());
    if user_message == starter {
        return None;
    }
    let quote = |message: &serenity::Message| {
        if message.kind == serenity::MessageType::ThreadCreated || !floor.selected(message) {
            return None;
        }
        message_context(message, &[])
    };
    if let Some(message) =
        cache.and_then(|cache| cache.message(ids::sdk_channel(parent), ids::sdk_message(starter)))
    {
        return quote(&message);
    }
    let read = Span::start(user_message.get(), "thread_starter_http");
    let route = Route::ChannelMessage {
        channel_id: ids::sdk_channel(parent),
        message_id: ids::sdk_message(starter),
    };
    let request = Request::new(route, LightMethod::Get);
    let lookup = admitted(http.fire::<serenity::MessageCreateEvent>(request));
    let result = tokio::time::timeout(Duration::from_secs(2), lookup).await;
    read.finish(match &result {
        Ok(Ok(_)) => "read",
        Ok(Err(_)) => "unavailable",
        Err(_) => "timeout",
    });
    let mut event = result.ok()?.ok()?;
    if let Some(cache) = cache {
        cache.update(&mut event);
    }
    quote(&event.message)
}

fn message_context(
    message: &serenity::Message,
    preceding_newest_first: &[(&str, &str)],
) -> Option<String> {
    let attachments: Vec<_> = message.attachments.iter().map(Into::into).collect();
    format_reply_context(
        &message.author.name,
        message.id.get(),
        message_text(message),
        &attachments,
        preceding_newest_first,
    )
}

fn update_code_fence(code_fence: &mut Option<(u8, usize)>, line: &str) {
    let trimmed = line.trim_start();
    let marker = trimmed.as_bytes().first().copied().unwrap_or_default();
    let width = trimmed.bytes().take_while(|&b| b == marker).count();
    if let Some((open_marker, open_width)) = *code_fence {
        if marker == open_marker && width >= open_width && trimmed[width..].trim().is_empty() {
            *code_fence = None;
        }
    } else if matches!(marker, b'`' | b'~') && width >= 3 {
        *code_fence = Some((marker, width));
    }
}

fn strip_subtext(content: &str) -> String {
    let mut code_fence = None;
    let mut lines = Vec::new();
    for line in content.lines() {
        if code_fence.is_none() && line.starts_with("-# ") {
            continue;
        }
        update_code_fence(&mut code_fence, line);
        lines.push(line);
    }
    lines.join("\n").trim().to_string()
}

fn truncate_reply_content(content: &str, max_len: usize) -> String {
    let trim = |s: &str, budget: usize| {
        let mut end = budget.min(s.len());
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        let prefix = &s[..end];
        let end = (end < s.len())
            .then(|| prefix.rfind('\n'))
            .flatten()
            .filter(|cut| *cut >= budget / 2)
            .unwrap_or(end);
        s[..end].to_owned()
    };
    let mut text = trim(content, max_len);
    loop {
        let mut code_fence = None;
        for line in text.lines() {
            update_code_fence(&mut code_fence, line);
        }
        let Some((marker, width)) = code_fence else {
            return text;
        };
        let closing = format!("\n{}", char::from(marker).to_string().repeat(width));
        if text.len() + closing.len() <= max_len {
            text.push_str(&closing);
            return text;
        }
        text = trim(&text, max_len.saturating_sub(closing.len()));
    }
}

fn format_reply_context(
    ref_author: &str,
    ref_message_id: u64,
    content: &str,
    attachments: &[AttachmentReplyItem],
    preceding_newest_first: &[(&str, &str)],
) -> Option<String> {
    let mut entries = Vec::new();
    let mut budget: usize = 1000;
    for (author, content) in preceding_newest_first.iter().take(4) {
        let content = strip_subtext(content);
        if content.is_empty() {
            continue;
        }
        let entry = format!("{}: {}", author, truncate_reply_content(&content, 300));
        let cost = entry.len() + usize::from(!entries.is_empty());
        if cost > budget {
            break;
        }
        budget -= cost;
        entries.push(entry);
    }
    entries.reverse();
    let mut parts = Vec::new();
    if !entries.is_empty() {
        parts.push(format!(
            "[Reply context — earlier messages]\n{}",
            entries.join("\n")
        ));
    }
    let content = strip_subtext(content);
    let target = if !content.is_empty() {
        Some(format!(
            "Content: {}",
            truncate_reply_content(&content, 500)
        ))
    } else if !attachments.is_empty() {
        Some(format_attachment_reply_content(ref_message_id, attachments))
    } else {
        None
    };
    if let Some(target) = target {
        parts.push(format!(
            "[Reply context — replied-to message]\nAuthor: {ref_author}\n{target}"
        ));
    }
    if parts.is_empty() {
        return None;
    }
    Some(format!(
        "{}\n[End of reply context — the user's reply follows]",
        parts.join("\n\n")
    ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AttachmentReplyItem {
    filename: String,
    size: u32,
    description: Option<String>,
}

impl From<&serenity::Attachment> for AttachmentReplyItem {
    fn from(attachment: &serenity::Attachment) -> Self {
        Self {
            filename: attachment.filename.clone(),
            size: attachment.size,
            description: attachment.description.clone(),
        }
    }
}

fn format_attachment_reply_content(
    ref_message_id: u64,
    attachments: &[AttachmentReplyItem],
) -> String {
    let mut lines = vec![
        format!("Canonical Discord message id: {ref_message_id}"),
        "Content: [message has attachments but no text]".to_string(),
        "Attachments:".to_string(),
    ];
    for (index, attachment) in attachments.iter().take(10).enumerate() {
        let description = attachment.description.as_deref().unwrap_or("").trim();
        let mut line = format!(
            "{}. {} ({} bytes)",
            index + 1,
            attachment.filename,
            attachment.size
        );
        if !description.is_empty() {
            line.push_str(&format!(" — {}", truncate_str(description, 160)));
        }
        lines.push(line);
    }
    if attachments.len() > 10 {
        lines.push(format!("... {} more attachment(s)", attachments.len() - 10));
    }
    lines.join("\n")
}

#[cfg(test)]
#[path = "reply_context/tests"]
mod tests {
    use super::*;

    #[test]
    fn newest_context_wins_the_budget_and_a_short_heading_keeps_its_body() {
        let body = format!("h\n{}", "한".repeat(200));
        let preceding = [
            ("newest", body.as_str()),
            ("second", &body),
            ("third", &body),
            ("oldest", &body),
        ];
        let reply = format_reply_context("target", 1, &body, &[], &preceding).unwrap();
        assert!(!reply.contains("oldest:"));
        assert!(reply.find("third:").unwrap() < reply.find("second:").unwrap());
        assert!(reply.find("second:").unwrap() < reply.find("newest:").unwrap());
        assert!(reply.contains(&format!("Content: h\n{}", "한".repeat(166))));
        assert_eq!(truncate_reply_content(&body, 5), "h\n한");
    }

    #[test]
    fn reply_context_removes_subtext_but_keeps_fenced_code() {
        let content = "before\n-# example\n```text\n-# example\n```\nafter\n-# example";
        let reply =
            format_reply_context("target", 1, content, &[], &[("earlier", content)]).unwrap();
        assert_eq!(
            reply,
            concat!(
                "[Reply context — earlier messages]\nearlier: before\n```text\n-# example\n```\nafter\n\n",
                "[Reply context — replied-to message]\nAuthor: target\nContent: before\n```text\n-# example\n```\nafter\n",
                "[End of reply context — the user's reply follows]"
            )
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reply_target_and_preceding_messages_obey_the_clear_floor_pg() -> anyhow::Result<()> {
        use crate::db::session_transcripts::{
            clear_fence_pg_tests::CLEARED, record_recent_context_boundary,
        };
        use crate::services::chat::terminal::relay_e2e::discord_mock as mock;
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let channel = ChannelId::new(mock::CHANNEL_ID);
        let pg = Some(&pool);
        record_recent_context_boundary(pg, &channel.to_string(), &CLEARED).await?;
        let old = mock::CHANNEL_ID + 1;
        let new = (chrono::Utc::now().timestamp_millis() as u64 + 60_000 - 1_420_070_400_000) << 22;
        let state = mock::DiscordMockState::new();
        state.seed_history_message(mock::history_message_json(old, "cleared-walnut", false));
        state.seed_history_message(mock::history_message_json(new - 1, "late-before", true));
        state.seed_history_message(mock::history_message_json(new, "fresh-apricot", false));
        let (proxy, gateway, server) = mock::start(state).await;
        let ctx = mock::serenity_context(proxy, gateway).await;
        let reply = |target, bot| -> serde_json::Result<serenity::Message> {
            let mut message = mock::history_message_json(new + 2, "current", false);
            message["message_reference"] = serde_json::json!({
                "type":0, "channel_id":channel.to_string(), "message_id":format!("{target}")
            });
            message["referenced_message"] = mock::history_message_json(target, "target", bot);
            serde_json::from_value(message)
        };
        let quote = |msg| build_reply_context(&ctx.http, pg, channel, msg);
        let old_reply = reply(old, false)?;
        let omitted = quote(&old_reply).await.unwrap();
        assert!(omitted.contains("지운 대화의 글에 단 답글"));
        assert!(!omitted.contains("target") && !omitted.contains("cleared-walnut"));
        let card = reply(new + 1, true)?;
        let text = quote(&card).await.unwrap();
        assert!(
            text.contains("target") && text.contains("fresh-apricot"),
            "selected notification missing: {text}"
        );
        assert!(!text.contains("cleared-walnut") && !text.contains("late-before"));
        let mut stale = reply(new + 1, true)?;
        stale.referenced_message.as_mut().unwrap().message_reference =
            old_reply.message_reference.clone();
        let omitted = quote(&stale).await.unwrap();
        assert!(omitted.contains("지운 대화의 글에 단 답글"));
        server.abort();
        pool.close().await;
        db.drop().await;
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_message_that_opened_a_thread_is_quoted_and_a_missing_one_is_skipped() {
        use crate::services::chat::terminal::relay_e2e::discord_mock;
        let parent = ChannelId::new(discord_mock::CHANNEL_ID);
        let thread = ChannelId::new(parent.get() + 1_000);
        let input = MessageId::new(parent.get() + 2_000);
        let mock = discord_mock::DiscordMockState::new();
        mock.add_thread(thread.get(), parent.get());
        let (proxy, gateway, server) = discord_mock::start(mock.clone()).await;
        let ctx = discord_mock::serenity_context(proxy, gateway).await;
        ctx.cache.set_max_messages(8);
        let floor = HistoryFloor {
            human: parent.get(),
            bot: u64::MAX,
        };
        let context =
            |id| thread_starter_context(&ctx.http, Some(&ctx.cache), parent, id, input, floor);
        assert_eq!(context(thread).await, None);
        let unanswered = mock.unhandled.lock().unwrap().clone();
        assert!(unanswered.is_empty(), "{unanswered:?}");
        let titled = ChannelId::new(parent.get() + 1_001);
        let mut created =
            discord_mock::history_message_json(titled.get(), "the thread title", false);
        created["type"] = 18.into();
        mock.seed_history_message(created);
        assert_eq!(context(titled).await, None);
        let notice = ChannelId::new(parent.get() + 1_002);
        let mut card = discord_mock::history_message_json(notice.get(), "", true);
        let text = "하루가 지나 글 1건을 처리하지 못했어요. 필요하면 다시 보내 주세요.";
        card["embeds"] = serde_json::json!([{
            "type":"rich", "title":"입력 만료", "color":0x3498DB, "description":text
        }]);
        mock.seed_history_message(card);
        let quote = context(notice).await.unwrap();
        assert!(quote.contains(text), "{quote}");
        mock.seed_history_message(discord_mock::history_message_json(
            thread.get(),
            "the login page is broken",
            false,
        ));
        mock.stall_message_read
            .store(thread.get(), Ordering::SeqCst);
        let slow = context(thread);
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(3), slow)
                .await
                .expect("a stalled starter must not block the turn"),
            None
        );
        assert_eq!(mock.stall_message_read.load(Ordering::SeqCst), 0);
        let quoted = context(thread).await.unwrap();
        assert!(
            quoted.contains("Author: queue-user\nContent: the login page is broken"),
            "{quoted}"
        );
        mock.stall_message_read
            .store(thread.get(), Ordering::SeqCst);
        assert_eq!(context(thread).await.as_deref(), Some(quoted.as_str()));
        assert_eq!(mock.stall_message_read.load(Ordering::SeqCst), thread.get());
        server.abort();
    }
}

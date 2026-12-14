use super::*;

pub(super) async fn build_reply_context(
    ctx: &serenity::Context,
    channel_id: serenity::ChannelId,
    new_message: &serenity::Message,
) -> Option<String> {
    let ref_msg = new_message.referenced_message.as_ref()?;
    let attachments = ref_msg
        .attachments
        .iter()
        .map(AttachmentReplyItem::from)
        .collect::<Vec<_>>();
    let history =
        crate::logging::intake_stage::Span::start(new_message.id.get(), "reply_history_http");
    let preceding = channel_id
        .messages(
            &ctx.http,
            serenity::builder::GetMessages::new()
                .before(ref_msg.id)
                .limit(4),
        )
        .await;
    history.finish(if preceding.is_ok() {
        "read"
    } else {
        "unavailable"
    });
    let preceding = preceding.unwrap_or_default();
    let preceding = preceding
        .iter()
        .map(|m| (m.author.name.as_str(), m.content.as_str()))
        .collect::<Vec<_>>();
    format_reply_context(
        &ref_msg.author.name,
        ref_msg.id.get(),
        &ref_msg.content,
        &attachments,
        &preceding,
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
        // Subtext inside a fenced code block is literal message content.
        if code_fence.is_none() && line.starts_with("-# ") {
            continue;
        }
        update_code_fence(&mut code_fence, line);
        lines.push(line);
    }
    lines.join("\n").trim().to_string()
}

fn truncate_reply_content(content: &str, max_len: usize) -> String {
    let mut text = truncate_str(content, max_len);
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
        // Reserve the closing line inside the content budget, then rescan the shorter text.
        text = truncate_str(&text, max_len.saturating_sub(closing.len()));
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
    for (author, content) in preceding_newest_first.iter().take(4).rev() {
        let content = strip_subtext(content);
        if content.is_empty() {
            continue;
        }
        let entry = format!("{}: {}", author, truncate_reply_content(&content, 300));
        if entry.len() > budget {
            break;
        }
        budget -= entry.len();
        entries.push(entry);
    }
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
mod tests {
    use super::*;

    #[test]
    fn attachment_reply_context_keeps_canonical_message_id_and_all_files() {
        let attachments = (1..=5)
            .map(|index| AttachmentReplyItem {
                filename: format!("photo-{index}.png"),
                size: 1024 * index,
                description: (index == 3).then_some("middle attachment".to_string()),
            })
            .collect::<Vec<_>>();
        let context = format_reply_context("사용자", 1500, "", &attachments, &[]).unwrap();
        assert!(context.starts_with("[Reply context — replied-to message]\nAuthor: 사용자\n"));
        assert!(context.ends_with("\n[End of reply context — the user's reply follows]"));
        assert!(context.contains("Canonical Discord message id: 1500"));
        assert!(context.contains("photo-1.png"));
        assert!(context.contains("photo-3.png"));
        assert!(context.contains("middle attachment"));
        assert!(context.contains("photo-5.png"));
    }
}

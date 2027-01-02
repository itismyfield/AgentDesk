use super::text_trim::truncate_str;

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

pub fn format_reply_context(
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
pub struct AttachmentReplyItem {
    pub filename: String,
    pub size: u32,
    pub description: Option<String>,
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
}

use super::super::answer_style::{append_queued_sources, retry_prompt_context};
pub use super::busy_inject::prepare_busy_uploads;
#[cfg(any(test, feature = "test-support"))]
pub use super::intake_turn::session_preparation::selected_reply;
pub use super::intake_turn::session_preparation::{
    Restore as SessionRestore, restore as restore_session,
};
pub use super::turn_context::TurnContext;
use super::*;
pub use crate::services::cluster::attachment_transfer::materialize::prepare as prepare_uploads;
use crate::services::turn_orchestrator::retry_prompt_codec::RetryPromptContext;

impl TurnContext<'_> {
    pub fn build(self) -> String {
        let mut chunks = Vec::new();
        if let Some(trigger) = self.trigger {
            chunks.push(trigger);
        }
        if let Some(recent) = self.recent {
            recent.append_rendered_context_to(&mut chunks);
        }
        if let Some(knowledge) = self.knowledge {
            chunks.push(knowledge.to_string());
        }
        if let Some(reply) = self.reply {
            chunks.push(reply.to_string());
        }
        let preserved = crate::services::chat::decision_drain::preserved_frame(
            self.author_name,
            &self.user_input,
        );
        let user_input = preserved.unwrap_or_else(|| {
            wrap_user_prompt_with_author(self.author_name, self.author_id, self.user_input)
        });
        let context = render_input_chunks(self.uploads, chunks, String::new());
        let context = crate::utils::format::normalize_line_separators(&context);
        render_input_chunks(&[], (!context.is_empty()).then_some(context), user_input)
    }
}

pub fn steering_frame(source: &str, author: u64, name: &str, body: &str) -> String {
    use crate::services::claude_tui::busy_inject::fresh_nonce;
    use crate::services::tui_input::human_frame::{joined_body, plain_inject};
    plain_inject(
        source,
        &author.to_string(),
        name,
        &fresh_nonce(),
        &joined_body(body),
    )
}

pub(super) fn headless_input(
    message: MessageId,
    owner: UserId,
    text: &str,
    source: Option<&str>,
    metadata: Option<&serde_json::Value>,
) -> crate::services::turn_orchestrator::Intervention {
    crate::services::chat::mailbox_ops::soft_input(
        message,
        owner,
        crate::services::chat::decision_drain::turn_input(text),
        metadata,
        Some("http_start"),
        build_headless_trigger_context(source, metadata),
    )
}

pub(super) fn headless_steering(
    message: MessageId,
    owner: UserId,
    name: &str,
    text: &str,
    source: Option<&str>,
    metadata: Option<&serde_json::Value>,
) -> (String, crate::services::turn_orchestrator::Intervention) {
    let input = headless_input(message, owner, text, source, metadata);
    let mut metadata = metadata.cloned();
    if let Some(serde_json::Value::Object(fields)) = metadata.as_mut() {
        fields.remove("human_input");
    }
    let metadata = metadata.filter(|value| value.as_object().is_none_or(|f| !f.is_empty()));
    let context = build_headless_trigger_context(source, metadata.as_ref());
    let body = render_input_chunks(&[], context, input.text.clone());
    (
        steering_frame("http_start", owner.get(), name, &body),
        input,
    )
}

pub fn render_input_chunks(
    uploads: &[String],
    context: impl IntoIterator<Item = String>,
    user_input: String,
) -> String {
    let mut chunks = Vec::new();
    if !uploads.is_empty() {
        chunks.push(uploads.join("\n"));
    }
    chunks.extend(context);
    if !user_input.is_empty() {
        chunks.push(user_input);
    }
    chunks.join("\n\n")
}

pub fn owned_original(
    request: &crate::services::cluster::intake_turn::IntakeRequest,
    author_is_bot: bool,
    uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
    durable_context: bool,
) -> crate::services::turn_orchestrator::Intervention {
    let reply = if durable_context {
        RetryPromptContext::restore(request.reply_context.clone())
    } else {
        RetryPromptContext::raw(request.reply_context.clone())
    };
    let mut original = build_race_requeued_intervention(
        request.request_owner,
        request.user_msg_id,
        &request.user_text,
        request.preserve_on_cancel,
        reply.encode(),
        request.has_reply_boundary,
        request.merge_consecutive,
        uploads,
    );
    original.author_is_bot = author_is_bot;
    let absorbed = request.source_message_ids.iter().copied();
    append_queued_sources(
        &mut original,
        absorbed.filter(|id| *id != request.user_msg_id),
        request.preserve_on_cancel,
    );
    original.with_verified_human_origin(request.prompt_origin.verified_human())
}

pub async fn busy_body(
    channel: u64,
    item: &crate::services::turn_orchestrator::PendingQueueItem,
    pool: Option<&sqlx::PgPool>,
) -> Result<String, String> {
    let uploads =
        prepare_busy_uploads(ChannelId::new(channel), &item.pending_uploads, pool).await?;
    let context = RetryPromptContext::restore(item.reply_context.clone());
    Ok(render_input_chunks(
        &uploads,
        retry_prompt_context::render(&context),
        item.text.clone(),
    ))
}

#[cfg(test)]
mod tests;

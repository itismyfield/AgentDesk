//! Shared preparation leaves raw provenance and file lifetimes with the caller.
use super::super::response_format::retry_prompt_context;
#[cfg(test)]
pub(in crate::services::discord) use super::intake_turn::session_preparation::selected_reply;
pub(in crate::services::discord) use super::intake_turn::session_preparation::{
    Restore as SessionRestore, restore as restore_session,
};
pub(in crate::services::discord) use super::turn_context::TurnContext;
use super::*;
use crate::services::cluster::attachment_transfer::{materialize, uploads::Upload};
use crate::services::turn_orchestrator::retry_prompt_codec::RetryPromptContext;

pub(in crate::services::discord) fn render_turn(input: TurnContext<'_>) -> String {
    let mut chunks = Vec::new();
    if let Some(trigger) = input.trigger {
        chunks.push(trigger);
    }
    if let Some(recent) = input.recent {
        recent.append_rendered_context_to(&mut chunks);
    }
    if let Some(knowledge) = input.knowledge {
        chunks.push(knowledge.to_string());
    }
    if let Some(reply) = input.reply {
        chunks.push(reply.to_string());
    }
    let user_input =
        wrap_user_prompt_with_author(input.author_name, input.author_id, input.user_input);
    let prompt = crate::services::provider::compact_resumed_provider_turn_prompt(
        input.provider,
        input.session_id,
        render_input_chunks(input.uploads, chunks, user_input),
    );
    crate::utils::format::normalize_line_separators(&prompt)
}

crate::router_upper_measure_visibility! { [
/// Input chunks have one ordering regardless of the transport's outer author frame.
], pub(in crate::services::discord), fn render_input_chunks(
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
}

crate::router_upper_measure_visibility! { [], pub(in crate::services::discord), async fn prepare_uploads(
    uploads: &[Upload],
    pool: Option<&sqlx::PgPool>,
) -> Result<materialize::MaterializedUploads, String> {
    materialize::prepare(uploads, pool).await
}
}

crate::router_upper_measure_visibility! { [], pub(in crate::services::discord), async fn prepare_busy_uploads(
    channel: ChannelId,
    uploads: &[Upload],
    pool: Option<&sqlx::PgPool>,
) -> Result<Vec<String>, String> {
    super::prepare_busy_inject_uploads(channel, uploads, pool).await
}
}

crate::router_upper_measure_visibility! { [
#[cfg(any(test, feature = "test-support"))]
], pub(in crate::services::discord), fn fresh_source(
    original: &crate::services::turn_orchestrator::PendingQueueItem,
    context: &RetryPromptContext,
) -> Result<crate::services::turn_orchestrator::PendingQueueItem, String> {
    if original
        .source_message_ids
        .iter()
        .any(|id| *id != original.message_id)
    {
        return Err("fresh source requires one explicit original".into());
    }
    let encoded = context.encode().ok_or("raw context serialization failed")?;
    if original
        .reply_context
        .as_ref()
        .is_some_and(|old| old != &encoded)
    {
        return Err("fresh source cannot replace existing reply context".into());
    }
    let mut original = original.clone();
    original.reply_context = Some(encoded);
    Ok(original)
}
}

crate::router_upper_measure_visibility! { [], pub(in crate::services::discord), fn owned_original(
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
    for source in request
        .source_message_ids
        .iter()
        .filter(|id| **id != request.user_msg_id)
    {
        original.source_message_ids.push(*source);
        let generation = original.queued_generation;
        let source = if request.preserve_on_cancel {
            crate::services::turn_orchestrator::SourceMessageQueuedGeneration::user_instruction(
                *source, generation,
            )
        } else {
            crate::services::turn_orchestrator::SourceMessageQueuedGeneration::new(
                *source, generation,
            )
        };
        original.source_message_queued_generations.push(source);
    }
    original
}
}

/// A queued original's body for a running turn, its uploads prepared first; a failed preparation
/// leaves it queued, unsent.
pub(in crate::services::discord) async fn busy_body(
    channel: u64,
    item: &crate::services::turn_orchestrator::PendingQueueItem,
    pool: Option<&sqlx::PgPool>,
) -> Result<String, String> {
    let uploads = prepare_busy_uploads(ChannelId::new(channel), &item.pending_uploads, pool).await;
    let uploads = uploads.map_err(|_| "NotSent(\"upload_materialization_failed\")".to_string())?;
    Ok(member_body(item, &uploads))
}

crate::router_upper_measure_visibility! { [
/// One queued original's prompt body as a single dispatch builds it before any channel prelude is
/// selected: its uploads, the restored reply context, then its text.
], pub(in crate::services::discord), fn member_body(
    item: &crate::services::turn_orchestrator::PendingQueueItem,
    uploads: &[String],
) -> String {
    let context = RetryPromptContext::restore(item.reply_context.clone());
    render_input_chunks(
        uploads,
        retry_prompt_context::render(&context),
        item.text.clone(),
    )
}
}

#[cfg(test)]
mod tests;

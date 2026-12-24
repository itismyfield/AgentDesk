//! Queued message payloads and their per-source ownership metadata.
use std::time::Instant;

use poise::serenity_prelude::{MessageId, UserId};

use crate::services::cluster::attachment_transfer::uploads::PendingUploads;

use super::retry_prompt_codec::{Preludes, RetryPromptContext};
use super::{QueuedRoute, SourceMessageQueuedGeneration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InterventionMode {
    Soft,
}

#[derive(Clone, Debug)]
pub struct SourceMessageTextSegment {
    pub message_id: MessageId,
    pub text: String,
}

impl SourceMessageTextSegment {
    pub fn new(message_id: MessageId, text: impl Into<String>) -> Self {
        Self {
            message_id,
            text: text.into(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Intervention {
    pub author_id: UserId,
    pub author_is_bot: bool,
    pub message_id: MessageId,
    pub queued_generation: u64,
    pub source_message_ids: Vec<MessageId>,
    pub source_message_queued_generations: Vec<SourceMessageQueuedGeneration>,
    pub source_text_segments: Vec<SourceMessageTextSegment>,
    pub text: String,
    pub mode: InterventionMode,
    pub created_at: Instant,
    pub reply_context: Option<String>,
    pub has_reply_boundary: bool,
    pub merge_consecutive: bool,
    pub pending_uploads: PendingUploads,
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static SOURCE_CLOCK_SAMPLE_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

impl Intervention {
    pub fn with_verified_human_origin(mut self, verified: bool) -> Self {
        if verified
            && !self.author_is_bot
            && crate::services::tui_input::input_key::is_real_discord_message_id_value(
                self.message_id.get(),
            )
            && self.source_message_ids.as_slice() == [self.message_id]
            && let [source] = self.source_message_queued_generations.as_mut_slice()
            && source.message_id == self.message_id
            && source.origin.is_none()
            && source.origin_id.is_none()
        {
            source.verified_human = true;
        }
        self
    }

    pub fn verified_human_origin(&self) -> bool {
        let mut seen = std::collections::HashSet::new();
        !self.author_is_bot
            && self.source_message_ids.contains(&self.message_id)
            && self.source_message_ids.len() == self.source_message_queued_generations.len()
            && self
                .source_message_ids
                .iter()
                .zip(&self.source_message_queued_generations)
                .all(|(id, source)| {
                    *id == source.message_id
                        && seen.insert(*id)
                        && crate::services::tui_input::input_key::is_real_discord_message_id_value(
                            id.get(),
                        )
                        && source.verified_human
                        && source.origin.is_none()
                        && source.origin_id.is_none()
                })
    }

    pub(super) fn retry_prompt_context_is_empty(&self) -> bool {
        self.reply_context.is_none()
            || RetryPromptContext::decode(self.reply_context.as_deref())
                .is_some_and(|ctx| ctx.raw.is_none() && ctx.selected == Preludes::default())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn source_clock_sample_hook_for_tests(hook: impl FnOnce() + 'static) {
        SOURCE_CLOCK_SAMPLE_HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    }

    /// The first route any source resolved before queueing; `None` resolves again on replay.
    pub fn queued_route(&self) -> Option<QueuedRoute> {
        self.source_message_queued_generations
            .iter()
            .find_map(|source| source.route)
    }

    /// Stamps every source with the route, so merges and per-source exits keep it.
    pub fn with_route(mut self, route: QueuedRoute) -> Self {
        if self.source_message_queued_generations.is_empty() {
            self.source_message_queued_generations = self.source_message_queued_generations();
        }
        for source in &mut self.source_message_queued_generations {
            source.route = Some(route);
        }
        self
    }

    /// Consecutive soft inputs from one author merge unless a reply boundary or two routes split them.
    pub(crate) fn merges_with(&self, incoming: &Intervention) -> bool {
        self.mode == InterventionMode::Soft
            && incoming.mode == InterventionMode::Soft
            && self.merge_consecutive
            && incoming.merge_consecutive
            && self.author_id == incoming.author_id
            && !self.has_reply_boundary
            && !incoming.has_reply_boundary
            && match (self.queued_route(), incoming.queued_route()) {
                (Some(held), Some(arrived)) => held == arrived,
                // A route-less input resolves again in this channel, so it takes the other's route.
                _ => true,
            }
    }

    pub fn preserve_on_cancel(&self) -> bool {
        self.source_message_queued_generations
            .iter()
            .any(|source| source.preserve_on_cancel)
    }

    pub fn source_message_queued_generations(&self) -> Vec<SourceMessageQueuedGeneration> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(hook) = SOURCE_CLOCK_SAMPLE_HOOK.with(|slot| slot.borrow_mut().take()) {
            hook();
        }
        let source_message_ids = if self.source_message_ids.is_empty() {
            vec![self.message_id]
        } else {
            self.source_message_ids.clone()
        };
        let mut owners = if self.source_message_queued_generations.is_empty() {
            source_message_ids
                .iter()
                .copied()
                .map(|message_id| {
                    SourceMessageQueuedGeneration::new(message_id, self.queued_generation)
                })
                .collect()
        } else {
            self.source_message_queued_generations.clone()
        };
        for message_id in source_message_ids {
            if !owners.iter().any(|owner| owner.message_id == message_id) {
                owners.push(SourceMessageQueuedGeneration::new(
                    message_id,
                    self.queued_generation,
                ));
            }
        }
        owners
    }

    pub fn source_text_segments(&self) -> Vec<SourceMessageTextSegment> {
        let source_message_ids = if self.source_message_ids.is_empty() {
            vec![self.message_id]
        } else {
            self.source_message_ids.clone()
        };
        if self.source_text_segments.is_empty() {
            return split_text_segments_for_sources(&source_message_ids, &self.text);
        }

        let mut segments = Vec::new();
        for message_id in source_message_ids {
            if let Some(segment) = self
                .source_text_segments
                .iter()
                .find(|segment| segment.message_id == message_id)
            {
                segments.push(segment.clone());
            } else {
                segments.push(SourceMessageTextSegment::new(message_id, String::new()));
            }
        }
        segments
    }
}

fn split_text_segments_for_sources(
    source_message_ids: &[MessageId],
    text: &str,
) -> Vec<SourceMessageTextSegment> {
    if source_message_ids.is_empty() {
        return Vec::new();
    }
    if source_message_ids.len() == 1 {
        return vec![SourceMessageTextSegment::new(source_message_ids[0], text)];
    }

    if text.matches('\n').count() + 1 != source_message_ids.len() {
        return source_message_ids
            .iter()
            .copied()
            .enumerate()
            .map(|(index, message_id)| {
                SourceMessageTextSegment::new(message_id, if index == 0 { text } else { "" })
            })
            .collect();
    }

    let mut pieces = text.splitn(source_message_ids.len(), '\n');
    source_message_ids
        .iter()
        .copied()
        .map(|message_id| {
            SourceMessageTextSegment::new(message_id, pieces.next().unwrap_or_default())
        })
        .collect()
}

use poise::serenity_prelude as serenity;
use serenity::{ChannelId, CreateAttachment, MessageId};
use std::sync::Arc;
#[cfg(any(test, feature = "test-support"))]
use std::sync::{LazyLock, Mutex};

use crate::domain::message_split::DISCORD_MSG_LIMIT;

use super::{
    SharedData,
    rate_limit_wait,
    response_sanitizer::subagent_notification_card,
};

pub mod text_reply;

pub type Error = Box<dyn std::error::Error + Send + Sync>;
type Context<'a> = poise::Context<'a, super::Data, Error>;
/// Invisible marker appended to newly-rendered placeholder cards so probes can
/// distinguish status surfaces from delivered answers that happen to start
/// with the same handoff header text.
pub(super) const PLACEHOLDER_PROBE_MARKER: &str = "\u{2063}\u{2062}\u{2063}\u{2062}";

pub(super) use super::reaction_lifecycle::is_real_discord_message_id;
#[cfg(any(test, feature = "test-support"))]
pub(super) use super::reaction_lifecycle::reaction_target_channel_for_shared;

#[path = "formatting/tool_markdown.rs"]
mod tool_markdown;

// These facade exports preserve the pre-split module paths even when a given
// build target has no in-crate consumer.
pub(crate) use crate::domain::tool_text::{
    normalize_allowed_tools, redact_sensitive_for_placeholder,
};
#[allow(unused_imports)]
pub use {self::tool_markdown::{BUILTIN_SKILLS, extract_skill_description, format_tool_input, is_command_tool_name, shorten_path, truncate_str}, crate::domain::tool_text::{ALL_TOOLS, canonical_tool_name}};

#[path = "formatting/streaming_status.rs"]
mod streaming_status;

#[cfg(test)]
use self::streaming_status::char_count;
#[allow(unused_imports)]
pub use {self::streaming_status::{build_processing_status_block, build_queued_placeholder, floor_char_boundary, preserve_previous_tool_status}, crate::domain::message_split::{byte_index_at_discord_message_units, discord_message_units}};

#[path = "formatting/delivery.rs"]
pub mod delivery;

pub use self::delivery::{build_long_message_attachment, send_long_message_ctx};
pub use crate::domain::message_split::{needs_multiple_messages, split_message};

#[allow(unused_imports)]
pub use self::delivery::{long_message_reply_builders, send_long_message_reply_ctx};

#[cfg(test)]
#[path = "formatting/status_panel_v2_formatter_tests.rs"]
mod status_panel_v2_formatter_tests;

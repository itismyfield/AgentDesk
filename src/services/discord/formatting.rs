use poise::serenity_prelude as serenity;
use serenity::CreateAttachment;

#[path = "formatting/text_reply.rs"]
pub mod text_reply;

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Context<'a> = poise::Context<'a, super::Data, Error>;

#[allow(unused_imports)]
pub use crate::domain::tool_text::{ALL_TOOLS, canonical_tool_name};
pub(crate) use crate::domain::tool_text::{
    normalize_allowed_tools, redact_sensitive_for_placeholder,
};

#[path = "formatting/streaming_status.rs"]
mod streaming_status;

#[cfg(test)]
use self::streaming_status::char_count;
#[allow(unused_imports)]
pub use crate::domain::message_split::{
    byte_index_at_discord_message_units, discord_message_units,
};

#[path = "formatting/delivery.rs"]
pub mod delivery;

pub use self::delivery::{build_long_message_attachment, send_long_message_ctx};
pub use crate::domain::message_split::{needs_multiple_messages, split_message};

#[allow(unused_imports)]
pub use self::delivery::{long_message_reply_builders, send_long_message_reply_ctx};

#[cfg(test)]
#[path = "formatting/status_panel_v2_formatter_tests.rs"]
mod status_panel_v2_formatter_tests;

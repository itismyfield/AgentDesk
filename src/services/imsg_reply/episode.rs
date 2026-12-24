//! Episode keys name the one turn an iMessage reached; a channel or a busy reading never does.

use crate::services::provider::ProviderKind;

/// A turn the server started or dequeued, named by the message id it claimed the mailbox with.
pub fn turn(provider: &ProviderKind, channel_id: u64, user_msg_id: u64) -> String {
    format!("turn:{}:{channel_id}:{user_msg_id}", provider.as_str())
}

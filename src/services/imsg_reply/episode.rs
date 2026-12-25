use crate::services::provider::ProviderKind;

pub fn turn(provider: &ProviderKind, channel_id: u64, user_msg_id: u64) -> String {
    format!("turn:{}:{channel_id}:{user_msg_id}", provider.as_str())
}

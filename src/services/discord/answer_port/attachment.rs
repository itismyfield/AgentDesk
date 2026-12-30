use poise::serenity_prelude as serenity;
use serenity::http::{Multipart, MultipartUpload};

use crate::services::chat::outbound::repost::RepostHttp;
use crate::services::tui_o::writer::PostOutcome;

pub(super) async fn post(
    transport: &RepostHttp,
    channel: u64,
    caption: String,
    reply_to: Option<u64>,
    bytes: Vec<u8>,
    filename: String,
) -> PostOutcome {
    let metadata = serenity::CreateAttachment::bytes(Vec::new(), filename.clone());
    use crate::domain::ids::{ChannelId, MessageId};
    use crate::services::chat::http;
    let message = http::outbound_text(
        &caption,
        http::NO_LINK_PREVIEWS,
        reply_to.map(|id| (ChannelId::new(channel), MessageId::new(id))),
        false,
        None,
    )
    .add_file(metadata);
    let payload = match serde_json::to_string(&message) {
        Ok(payload) => payload,
        Err(error) => return PostOutcome::Withheld(format!("attachment payload: {error}")),
    };
    let multipart = Multipart {
        upload: MultipartUpload::Attachments(vec![serenity::CreateAttachment::bytes(
            bytes, filename,
        )]),
        fields: Vec::new(),
        payload_json: Some(payload),
    };
    transport.send_message(channel, multipart).await
}

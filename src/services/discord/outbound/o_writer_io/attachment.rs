//! Assemble the writer's one-file Discord multipart request.

use poise::serenity_prelude as serenity;
use serenity::http::{Multipart, MultipartUpload};

pub(super) fn multipart(
    channel: u64,
    caption: String,
    bytes: Vec<u8>,
    filename: String,
) -> Result<Multipart, serde_json::Error> {
    let metadata = serenity::CreateAttachment::bytes(Vec::new(), filename.clone());
    let message = super::super::notification_policy::scoped_message(channel)
        .content(caption)
        .allowed_mentions(crate::services::message_outbox::mentions::relay_allowed_mentions())
        .add_file(metadata);
    Ok(Multipart {
        upload: MultipartUpload::Attachments(vec![serenity::CreateAttachment::bytes(
            bytes, filename,
        )]),
        fields: Vec::new(),
        payload_json: Some(serde_json::to_string(&message)?),
    })
}

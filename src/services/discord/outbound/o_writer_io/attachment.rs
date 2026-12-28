use poise::serenity_prelude as serenity;
use serenity::http::{Multipart, MultipartUpload};

use crate::services::discord::outbound::o_writer_repost_io::RepostHttp;
use crate::services::tui_o::writer::PostOutcome;

pub(super) async fn post(
    transport: &RepostHttp,
    channel: u64,
    caption: String,
    bytes: Vec<u8>,
    filename: String,
) -> PostOutcome {
    let metadata = serenity::CreateAttachment::bytes(Vec::new(), filename.clone());
    let message = crate::services::discord::http::text_message(None)
        .content(caption)
        .allowed_mentions(crate::services::discord::http::relay_allowed_mentions())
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

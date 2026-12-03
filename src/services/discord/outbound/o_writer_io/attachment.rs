//! The O writer's one-file Discord post and its Created acknowledgement.

use poise::serenity_prelude as serenity;
use serenity::http::{Multipart, MultipartUpload};

use crate::services::legacy_body_census::request_context::census_scope;
use crate::services::tui_o::repost::{io::RepostHttp, send::WireOutcome};
use crate::services::tui_o::writer::{PostOutcome, SeenMessage};

pub(super) async fn post(
    transport: &RepostHttp,
    channel: u64,
    caption: String,
    bytes: Vec<u8>,
    filename: String,
) -> PostOutcome {
    let multipart = match multipart(channel, caption, bytes, filename) {
        Ok(multipart) => multipart,
        Err(error) => return PostOutcome::Withheld(format!("attachment payload: {error}")),
    };
    census_scope(None, async {
        match transport.send_message(channel, multipart).await {
            WireOutcome::Created(message) => {
                crate::services::legacy_body_census::transport::record_o_created(
                    channel, message.id, None,
                );
                PostOutcome::Created(SeenMessage {
                    id: message.id,
                    author_id: message.author_id,
                    content: message.content,
                })
            }
            WireOutcome::Refused(status) => PostOutcome::Refused(status),
            WireOutcome::Uncertain(reason) => PostOutcome::Uncertain(reason),
            outcome => PostOutcome::Uncertain(format!("{outcome:?}")),
        }
    })
    .await
}

fn multipart(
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

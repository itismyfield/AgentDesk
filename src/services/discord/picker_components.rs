use crate::services::discord::formatting::text_reply;

use poise::serenity_prelude as serenity;

use super::Error;

pub(super) fn selected_string_value(
    kind: &serenity::ComponentInteractionDataKind,
) -> Option<String> {
    match kind {
        serenity::ComponentInteractionDataKind::StringSelect { values } => values.first().cloned(),
        _ => None,
    }
}

pub(super) async fn ephemeral_reply(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    message: impl Into<String>,
) -> Result<(), Error> {
    component
        .create_response(
            ctx,
            serenity::CreateInteractionResponse::Message(
                text_reply::response().content(message).ephemeral(true),
            ),
        )
        .await?;
    Ok(())
}

pub(super) async fn private_followup(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    message: impl Into<String>,
) -> Result<(), Error> {
    component
        .create_followup(ctx, text_reply::followup().content(message).ephemeral(true))
        .await?;
    Ok(())
}

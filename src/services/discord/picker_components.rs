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
                serenity::CreateInteractionResponseMessage::new()
                    .content(message)
                    .ephemeral(true),
            ),
        )
        .await?;
    Ok(())
}

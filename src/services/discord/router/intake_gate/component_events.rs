use super::*;

pub(super) async fn handle_component_if_applicable(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    data: &Data,
) -> Result<bool, Error> {
    #[cfg(unix)]
    if super::super::herdr_consent::component(ctx, component, data).await? {
        return Ok(true);
    }
    crate::services::discord::delegation_card::component(ctx, component, data).await
}

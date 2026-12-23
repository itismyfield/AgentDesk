use crate::services::discord::session_runtime::auto_restore_session;
use crate::services::discord::{Context, Error, text_reply};

pub(super) async fn run_pwd(ctx: Context<'_>) -> Result<(), Error> {
    auto_restore_session(&ctx.data().shared, ctx.channel_id(), ctx.serenity_context()).await;

    let current_path = {
        let data = ctx.data().shared.core.lock().await;
        let session = data.sessions.get(&ctx.channel_id());
        session.and_then(|s| s.current_path.clone())
    };

    match current_path {
        Some(path) => text_reply::say(ctx, format!("`{}`", path)).await?,
        None => {
            text_reply::say(ctx, "No active session. Set a workspace in agentdesk.yaml.").await?
        }
    };
    Ok(())
}

use std::sync::Arc;

use super::DiscordBotSettings;
use crate::domain::ids::UserId;
use crate::services::discord::SharedData;

pub async fn check_auth(
    user_id: UserId,
    user_name: &str,
    shared: &Arc<SharedData>,
    _token: &str,
) -> bool {
    let uid = user_id.get();
    let (authorized, owner_missing) = {
        let settings =
            crate::logging::intake_stage::lock_wait("auth_settings_lock", shared.settings.read())
                .await;
        (
            user_is_authorized(&settings, uid),
            settings.owner_user_id.is_none(),
        )
    };

    if !authorized {
        let ts = chrono::Local::now().format("%H:%M:%S");
        if owner_missing {
            tracing::info!(
                "  [{ts}] ✗ Rejected: {user_name} (id:{}) — owner_user_id is not configured",
                uid
            );
        } else {
            tracing::info!("  [{ts}] ✗ Rejected: {user_name} (id:{})", uid);
        }
    }

    authorized
}

pub fn user_is_authorized(settings: &DiscordBotSettings, user_id: u64) -> bool {
    settings.owner_user_id.is_some()
        && (settings.allow_all_users
            || settings.owner_user_id == Some(user_id)
            || settings.allowed_user_ids.contains(&user_id))
}

pub async fn author_authorized(shared: &Arc<SharedData>, user_id: u64) -> bool {
    let settings = shared.settings.read().await;
    user_is_authorized(&settings, user_id)
}

pub async fn check_owner(user_id: UserId, shared: &Arc<SharedData>) -> bool {
    let settings = shared.settings.read().await;
    settings.owner_user_id == Some(user_id.get())
}

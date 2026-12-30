use poise::serenity_prelude::{
    ChannelId, Error, Http, UserId,
    http::{LightMethod, Request, Route},
};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) async fn archive(
    http: &Http,
    thread: &str,
    expect_parent: &str,
    remove_owner: bool,
    owner_id: Option<u64>,
) -> Result<Value, String> {
    let owner = if remove_owner {
        let id = owner_id
            .filter(|id| *id != 0)
            .ok_or("cannot remove owner: discord.owner_id is not configured")?;
        Some(UserId::new(id))
    } else {
        None
    };
    let thread_id = thread
        .parse::<ChannelId>()
        .map_err(|err| format!("invalid thread id {thread:?}: {err}"))?;
    let expected_parent_id = expect_parent
        .parse::<ChannelId>()
        .map_err(|err| format!("invalid expected parent id {expect_parent:?}: {err}"))?;

    let route = Route::Channel {
        channel_id: thread_id,
    };
    let channel: Value = http
        .fire(Request::new(route, LightMethod::Get))
        .await
        .map_err(|err| format!("read thread {thread_id}: {err}"))?;
    if !matches!(channel["type"].as_u64(), Some(10..=12)) {
        return Err(format!("channel {thread_id} is not a Discord thread"));
    }
    let parent_id = ChannelId::deserialize(&channel["parent_id"])
        .map_err(|err| format!("invalid parent_id for thread {thread_id}: {err}"))?;
    if parent_id != expected_parent_id {
        return Err(format!(
            "thread {thread_id} has parent {parent_id}, expected {expected_parent_id}"
        ));
    }

    let already_archived = is_archived(&channel);
    let patch_archived = |archived: bool| {
        let body = json!({ "archived": archived }).to_string().into_bytes();
        http.fire::<Value>(Request::new(route, LightMethod::Patch).body(Some(body)))
    };
    let mut needs_archive = !already_archived;
    let mut owner_error = None;
    if let Some(user) = owner {
        let mut removal = http.remove_thread_channel_member(thread_id, user).await;
        if already_archived && status(&removal) == Some(400) {
            removal = patch_archived(false).await.map(drop);
            needs_archive = !matches!(status(&removal), Some(400..=499));
            if removal.is_ok() {
                removal = http.remove_thread_channel_member(thread_id, user).await;
            }
        }
        if status(&removal) != Some(404) {
            owner_error = removal.err();
        }
    }
    if needs_archive {
        let updated = patch_archived(true)
            .await
            .map_err(|err| format!("archive thread {thread_id}: {err}"))?;
        if !is_archived(&updated) {
            return Err(format!(
                "Discord did not confirm archival of thread {thread_id}"
            ));
        }
    }

    let mut result = json!({
        "id": thread_id.to_string(),
        "parent_channel_id": parent_id.to_string(),
        "archived": true,
        "already_archived": already_archived,
    });
    if let Some(err) = owner_error {
        eprintln!("command bot could not remove owner from thread {thread_id}: {err}");
        result["owner_remove_error"] = json!(err.to_string());
    }
    Ok(result)
}

fn status(result: &Result<(), Error>) -> Option<u16> {
    match result {
        Err(Error::Http(err)) => err.status_code().map(|status| status.as_u16()),
        _ => None,
    }
}

fn is_archived(channel: &Value) -> bool {
    channel["thread_metadata"]["archived"].as_bool() == Some(true)
}

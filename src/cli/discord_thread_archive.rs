use poise::serenity_prelude::{
    ChannelId, Http,
    http::{LightMethod, Request, Route},
};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) async fn archive(
    http: &Http,
    thread: &str,
    expect_parent: &str,
) -> Result<Value, String> {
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
    if !already_archived {
        let request =
            Request::new(route, LightMethod::Patch).body(Some(br#"{"archived":true}"#.to_vec()));
        let updated: Value = http
            .fire(request)
            .await
            .map_err(|err| format!("archive thread {thread_id}: {err}"))?;
        if !is_archived(&updated) {
            return Err(format!(
                "Discord did not confirm archival of thread {thread_id}"
            ));
        }
    }

    Ok(json!({
        "id": thread_id.to_string(),
        "parent_channel_id": parent_id.to_string(),
        "archived": true,
        "already_archived": already_archived,
    }))
}

fn is_archived(channel: &Value) -> bool {
    channel["thread_metadata"]["archived"].as_bool() == Some(true)
}

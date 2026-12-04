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

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{Json, Router, body::Bytes, routing::get};
    use poise::serenity_prelude::HttpBuilder;

    use super::*;
    use crate::test_support::wait::{WAIT_CAP, await_within};

    #[tokio::test]
    async fn thread_archive_refuses_foreign_parent_and_archives_owned() {
        for (expect_parent, kind, already_archived, confirmed, error, patch_count) in [
            (
                "101",
                11,
                false,
                true,
                Some("has parent 100, expected 101"),
                0,
            ),
            ("100", 11, false, true, None, 1),
            ("100", 12, true, true, None, 0),
            ("100", 0, false, true, Some("not a Discord thread"), 0),
            ("100", 10, false, false, Some("did not confirm archival"), 1),
        ] {
            let mut channel = json!({ "id": "300", "parent_id": "100", "type": kind });
            if kind != 0 {
                channel["thread_metadata"] = json!({ "archived": already_archived });
            }
            let mut updated = channel.clone();
            updated["thread_metadata"] = json!({ "archived": confirmed });
            let patches = Arc::new(Mutex::new(Vec::new()));
            let received = Arc::clone(&patches);
            let app = Router::new().route(
                "/api/v10/channels/300",
                get(move || async move { Json(channel) }).patch(move |body: Bytes| async move {
                    received
                        .lock()
                        .unwrap()
                        .push(serde_json::from_slice::<Value>(&body).ok());
                    Json(updated)
                }),
            );
            let listener = await_within(tokio::net::TcpListener::bind("127.0.0.1:0"), WAIT_CAP)
                .await
                .unwrap();
            let http = HttpBuilder::new("test-token")
                .proxy(format!("http://{}", listener.local_addr().unwrap()))
                .ratelimiter_disabled(true)
                .build();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let result = await_within(archive(&http, "300", expect_parent), WAIT_CAP).await;
            server.abort();

            assert_eq!(
                *patches.lock().unwrap(),
                vec![Some(json!({ "archived": true })); patch_count]
            );
            if let Some(error) = error {
                assert!(result.unwrap_err().contains(error));
            } else {
                assert_eq!(
                    result.unwrap(),
                    json!({
                        "id": "300", "parent_channel_id": "100",
                        "archived": true, "already_archived": already_archived,
                    })
                );
            }
        }
    }
}

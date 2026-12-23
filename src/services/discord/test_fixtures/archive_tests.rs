use std::sync::Arc;

pub struct ArchiveMock {
    pub discord: crate::services::discord::test_fixtures::discord_http::MockDiscord,
    archived: Arc<tokio::sync::Notify>,
    thread: u64,
}

impl ArchiveMock {
    pub async fn start(channel: u64) -> Self {
        Self::start_from(channel, channel, "test").await
    }

    pub async fn start_from(source: u64, channel: u64, parent_name: &str) -> Self {
        use crate::services::discord::test_fixtures::discord_http::{MockDiscord, message_json};
        use serde_json::json;
        let parent_name = parent_name.to_owned();
        let thread = channel.max(source) + 1;
        let archived = Arc::new(tokio::sync::Notify::new());
        let done = archived.clone();
        let discord = MockDiscord::start_with(Arc::new(move |method, path| {
            let child = json!({"id":thread,"type":11,"parent_id":channel,
                 "owner_id":44,"guild_id":"42","name":"test"});
            let root = format!("/api/v10/channels/{channel}");
            let child_path = format!("/api/v10/channels/{thread}");
            match (method.as_str(), path) {
                ("GET", "/api/v10/users/@me") =>
                    Some((200, json!({"id":"44","username":"bot","discriminator":"0001","bot":true}))),
                ("GET", "/api/v10/guilds/42/threads/active") =>
                    Some((200, json!({"threads":[child],"members":[],"has_more":false}))),
                ("GET", path) if path == root =>
                    Some((200, json!({"id":channel,"type":0,"guild_id":"42","name":parent_name}))),
                ("GET", path) if path == format!("/api/v10/channels/{source}") =>
                    Some((200, json!({"id":source,"type":11,"guild_id":"42","parent_id":channel,"name":"busy-thread"}))),
                ("GET", path) if path == format!("{root}/messages/{thread}") => {
                    let mut card = message_json(thread, channel, 44, "", "2026-12-05T14:00:00Z");
                    card["components"] = json!([{"type":1,"components":[{"type":2,"style":1,
                        "custom_id":format!("adk:bg:connect:{source}"),"disabled":true,"label":"연결됨"}]}]);
                    Some((200, card))
                }
                ("PATCH", path) if path == child_path => {
                    done.notify_one();
                    Some((200, child))
                }
                _ => None,
            }
        })).await;
        Self {
            discord,
            archived,
            thread,
        }
    }

    fn archive_writes(&self) -> Vec<String> {
        let prefix = format!("PATCH /api/v10/channels/{} ", self.thread);
        self.discord
            .every_write()
            .into_iter()
            .filter(|call| call.starts_with(&prefix))
            .collect()
    }

    pub async fn archived_once(&self) {
        use crate::test_support::wait::{WAIT_CAP, await_within};
        await_within(self.archived.notified(), WAIT_CAP).await;
        let writes = self.archive_writes();
        assert_eq!(writes.len(), 1, "{writes:?}");
        let body: serde_json::Value =
            serde_json::from_str(&writes[0][writes[0].find('{').unwrap()..]).unwrap();
        assert_eq!(body["archived"], true);
    }

    pub async fn no_new_archive(&self, prior: usize) {
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(200),
                self.archived.notified()
            )
            .await
            .is_err()
        );
        assert_eq!(self.archive_writes().len(), prior);
    }
}

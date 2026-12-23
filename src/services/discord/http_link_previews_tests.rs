use super::*;
use crate::config::snapshot_reader_support::{Fixture, isolated};
use crate::services::discord::formatting::text_reply;
use crate::services::discord::test_fixtures::discord_http::MockDiscord;
use adk_runtime::services::session_host::surface_policy::{Relation, force_relation_for_test};

#[test]
fn agent_text_create_and_edit_follow_live_parent_but_controls_do_not() {
    isolated(|| {
        let fixture = Fixture::new();
        let omitted = "agents:\n  - id: relay\n    name: Relay\n    channels:\n      claude: {id: '42'}\n";
        fixture.install(omitted, &omitted.replace("    channels:", "    link_previews: true\n    channels:"));
        let _relation = force_relation_for_test(43, Relation::Child { parent: 42 });
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            let mock = MockDiscord::start().await;
            let text = "https://example.test/article";
            let id = MessageId::new(7);
            for enabled in [false, true] {
                if enabled {
                    fixture.reload();
                }
                for channel in [ChannelId::new(42), ChannelId::new(43)] {
                    send_channel_message(&mock.http, channel, text).await.unwrap();
                    edit_channel_message(&mock.http, channel, id, text).await.unwrap();
                    send_channel_message_with_components(&mock.http, channel, text, vec![]).await.unwrap();
                    edit_channel_message_with_components(&mock.http, channel, id, Some(text), vec![]).await.unwrap();
                    let writes = mock.requests_for(channel.get());
                    let latest = &writes[writes.len() - 4..];
                    for (write, method, flags) in [
                        (&latest[0], "POST ", if enabled { 0 } else { 4 }),
                        (&latest[1], "PATCH ", if enabled { 0 } else { 4 }),
                        (&latest[2], "POST ", 4),
                        (&latest[3], "PATCH ", 4),
                    ] {
                        assert!(write.starts_with(method));
                        let payload: serde_json::Value = serde_json::from_str(write.splitn(3, ' ').nth(2).unwrap()).unwrap();
                        assert_eq!(payload["content"], text);
                        assert_eq!(payload["flags"], flags, "{write}");
                    }
                }
                for slash in [
                    serde_json::to_value(text_reply::response()).unwrap(),
                    serde_json::to_value(text_reply::followup()).unwrap(),
                    serde_json::to_value(text_reply::edit()).unwrap(),
                ] {
                    assert_eq!(slash["flags"], NO_LINK_PREVIEWS.bits());
                }
            }
        });
    });
}

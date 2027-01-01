use super::*;
use crate::services::tui_o::writer::test_support::FooterWriter;

async fn worker_turn(writer: &mut FooterWriter, id: &str) -> String {
    let _root = fixture_runtime_root(writer.root());
    writer.turn(id).await
}

#[test]
fn usage_footer_slash_reaches_remote_o_writer_after_restart_pg() {
    isolated(async {
        use crate::db::test_postgres_db::TestPostgresDb;

        let db = TestPostgresDb::create().await;
        let gateway_pool = db.connect_and_migrate().await;
        let writer_pool = crate::db::postgres::connect_test_pool(&db.database_url, "footer writer")
            .await
            .unwrap();
        let rig = Rig::new().await;
        let mut data = data(ProviderKind::Claude);
        data.shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                gateway_pool.clone(),
            ));
        data.shared.settings.write().await.owner_user_id = Some(42);
        let channel = discord_mock::CHANNEL_ID;
        let mut worker = FooterWriter::new(channel, writer_pool.clone());
        let mut other = FooterWriter::new(channel + 1, writer_pool.clone());
        assert_ne!(
            std::env::var_os("AGENTDESK_ROOT_DIR").as_deref(),
            Some(worker.root().as_os_str())
        );

        let change = |action, expected| {
            let (rig, data) = (&rig, &data);
            async move {
                rig.forget();
                let result = rig.invoke_inner(data, "usage-footer", action, false).await;
                assert_eq!(result["allowed"], true);
                assert_eq!(result["replies"][0]["type"], 5);
                assert_eq!(result["replies"][0]["data"]["flags"], 64);
                let reply = result["messages"].as_array().unwrap().last().unwrap();
                assert_eq!(reply["content"], expected);
                assert_eq!(reply["flags"], 68);
            }
        };
        let off = "이 채널의 턴 끝 한도 표시를 껐어요.";
        change(Some(("action", "off")), off).await;
        let first = worker_turn(&mut worker, "remote-off").await;
        assert_eq!(first.lines().count(), 1, "{first}");
        change(None, "이 채널의 턴 끝 한도 표시를 켰어요.").await;
        let second = worker_turn(&mut worker, "remote-on").await;
        assert!(second.contains("\n-# 5h 24% ("), "{second}");
        change(Some(("action", "off")), off).await;
        worker.restart();
        let restarted = worker_turn(&mut worker, "restarted-off").await;
        assert_eq!(restarted.lines().count(), 1, "{restarted}");
        let untouched = worker_turn(&mut other, "other-channel").await;
        assert!(untouched.contains("\n-# 5h 24% ("), "{untouched}");

        use crate::services::chat::runtime_store::usage_footer;
        for (provider, name) in [
            (ProviderKind::Claude, "example-cc"),
            (ProviderKind::Codex, "example-cdx"),
        ] {
            let rig = Rig::new_for_channel(name).await;
            let official = Data {
                provider,
                token: data.token.clone(),
                shared: data.shared.clone(),
            };
            for action in ["on", "off", "on"] {
                rig.forget();
                let result = rig
                    .invoke_inner(&official, "usage-footer", Some(("action", action)), false)
                    .await;
                assert_eq!(result["allowed"], true, "{name} {action}: {result}");
                let shown = usage_footer::enabled(Some(&writer_pool), channel).await;
                assert_eq!(shown, action == "on", "{name}");
            }
        }

        let toggle = usage_footer::update;
        let (a, b) = tokio::join!(
            toggle(Some(&gateway_pool), channel + 1, None),
            toggle(Some(&writer_pool), channel + 1, None),
        );
        assert_ne!(a.unwrap(), b.unwrap());
        assert!(
            worker_turn(&mut other, "after-two-toggles")
                .await
                .contains("\n-# 5h 24% (")
        );
    });
}

#[test]
fn first_slash_commands_in_a_thread_start_from_its_parents_settings_pg() {
    isolated(async {
        use crate::db::test_postgres_db::TestPostgresDb;
        use crate::services::chat::runtime_store::usage_footer;

        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let network = Network {
            thread: true,
            payload: true,
            ..Default::default()
        };
        let rig = Rig::network("example-cc", network).await;
        let mut data = data(ProviderKind::Claude);
        data.shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
        data.shared.settings.write().await.owner_user_id = Some(42);
        let parent = discord_mock::CHANNEL_ID + 10;
        let model = "claude-parent-choice";
        let models = &data.shared.overrides.model_overrides;
        models.insert(ChannelId::new(parent), model.into());
        usage_footer::update(Some(&pool), parent, Some(false))
            .await
            .unwrap();

        let card =
            rig.invoke(&data, "model", None).await["replies"][0]["data"]["embeds"][0].to_string();
        rig.forget();
        let toggled = rig.invoke(&data, "usage-footer", None).await;
        let notice = toggled["messages"].as_array().unwrap().last().unwrap()["content"].clone();
        assert_eq!(
            (card.contains(model), notice.as_str().unwrap()),
            (true, "이 채널의 턴 끝 한도 표시를 켰어요."),
            "{card}"
        );
        pool.close().await;
        db.drop().await;
    });
}

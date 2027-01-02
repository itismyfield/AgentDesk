use super::*;
use crate::db::agents::{self, AutoPlan, ChannelAssignment, ConversationRoute};
use crate::domain::{ids::ChannelId, provider::ProviderKind};
use crate::services::chat::agy_delivery::producer::{for_discord_turn, recorded_request};
use crate::services::chat::models::launch::auto_assignment_defaults;
use crate::services::platform::with_provider_execution_context;
use crate::services::provider_cli::ProviderExecutionContext;
use std::{fs, os::unix::fs::PermissionsExt};

#[test]
fn auto_stream_opens_with_assignment_and_resolved_permissions_pg() {
    crate::config::snapshot_reader_support::isolated(|| {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let _switch = crate::config_live_reload::enable_channel_ai_switch_for_test();
        let cwd = root.path().canonicalize().unwrap();
        let fake = cwd.join("cswap");
        let accounts = json!({
            "activeAccountNumber": 1,
            "accounts": [
                {"alias":"personal","email":"personal+x","number":1,"active":true},
                {"alias":"fixture","email":"fixture+x","number":2,"active":false,
                 "usageStatus":"ok","usageAgeSeconds":0,
                 "usage":{"fiveHour":{"pct":0},"sevenDay":{"pct":10}}}
            ]
        });
        fs::write(&fake, format!("#!/bin/sh\necho '{accounts}'\n")).unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
        let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
        let _env = [
            set("HOME", &cwd),
            set("XDG_DATA_HOME", &cwd),
            set("AGENTDESK_CSWAP_PATH", &fake),
        ];
        let org = crate::services::chat::runtime_store::org_schema_path().unwrap();
        fs::create_dir_all(org.parent().unwrap()).unwrap();
        fs::write(org,json!({"version":1,"agents":{},"provider_auth_profiles":{"work":{"provider":"claude","cswap_account":"fixture"}},"provider_auth_fallbacks":{"claude":{"project_profiles":["work"]}}}).to_string()).unwrap();
        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(check_streams(&cwd));
    });
}

async fn check_streams(cwd: &Path) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    agents::insert_agent_channels_for_tests(&pool, "auto-solo", Some("103"), None).await;
    agents::set_auto_channel_mode(&pool, 103, 103, true)
        .await
        .unwrap();
    for (id, dialect, model, key, effort, mode, profile) in [
        (
            201,
            Dialect::Claude,
            "sonnet",
            "effort",
            "low",
            Some("auto"),
            Some("work"),
        ),
        (
            202,
            Dialect::Claude,
            "opus",
            "effort",
            "high",
            Some("bypassPermissions"),
            None,
        ),
        (
            203,
            Dialect::Codex,
            "gpt-6.3-astra",
            "reasoning_effort",
            "high",
            Some("agent-full-access"),
            None,
        ),
        (
            204,
            Dialect::Agy,
            "gemini-pro",
            "thought_level",
            "low",
            None,
            None,
        ),
    ] {
        let AutoPlan::Pick(pick) =
            agents::prepare_auto_channel(&pool, id, 103, &ProviderKind::Claude, Some(1))
                .await
                .unwrap()
        else {
            panic!("expected a fresh thread")
        };
        let choice = ChannelAssignment {
            provider: dialect.provider(),
            model: model.into(),
            effort: effort.into(),
            reason: "selected:중".into(),
        };
        let ConversationRoute::Assigned(saved) = pick.finish(&pool, choice).await.unwrap() else {
            panic!("expected an assignment")
        };
        let settings =
            auto_assignment_defaults(Some(&pool), ChannelId::new(id), &saved.provider, true)
                .await
                .unwrap()
                .unwrap();
        let context = ProviderExecutionContext {
            provider: saved.provider.as_str().into(),
            channel_id: Some(id.to_string()),
            project_account: profile.map(|name| (103, Some(name.into()))),
            ..Default::default()
        };
        let path = cwd.to_owned();
        let request = tokio::task::spawn_blocking(move || {
            with_provider_execution_context(context, || {
                for_discord_turn(
                    (saved.provider, Some(id)),
                    "hello".into(),
                    None,
                    Default::default(),
                    (settings.0, settings.1, None, None),
                    path,
                    Duration::from_secs(10),
                )
            })
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(Dialect::named(request.provider.as_str()), Some(dialect));
        within(async {
            let mut stream=Stream::start_on(dialect,id,cwd).await;
            let recorded=recorded_request(stream.relay.key,&request,None,&[]);
            assert_eq!(recorded.cswap_account,profile.map(|_|"fixture"));
            let (done,seen)=stream.turn(recorded,async |agent:&mut Agent| {
                agent.greet().await;
                let open=agent.frame().await;
                assert_eq!(open["method"],"session/new");
                let params=&open["params"];
                assert_eq!(params["configOptions"][0]["value"],json!(mode));
                let mut opened=agent.opened();
                if profile.is_some(){
                    assert_eq!(params["_meta"]["claudeCode"]["options"]["allowDangerouslySkipPermissions"],false);
                    opened["configOptions"][0]["currentValue"]=json!("auto");
                }
                let settings=[("model",model),(key,effort)];
                for (key,value) in settings {
                    opened["configOptions"].as_array_mut().unwrap().push(json!({"id":key,"type":"select","currentValue":"default","options":[{"value":value}]}));
                }
                agent.reply(open["id"].clone(),opened.clone()).await;
                for (i,(key,value)) in settings.into_iter().enumerate(){
                    let write=agent.frame().await;
                    assert_eq!(write["method"],"session/set_config_option");
                    assert_eq!(write["params"]["configId"],key);
                    assert_eq!(write["params"]["value"],value);
                    opened["configOptions"][i+1]["currentValue"]=json!(value);
                    agent.reply(write["id"].clone(),opened.clone()).await;
                }
                let prompt=agent.peer.request("session/prompt").await;
                agent.end(prompt).await;
            }).await;
            done.unwrap();
            assert!(seen.ready);
        }).await;
    }
    pool.close().await;
    db.drop().await;
}

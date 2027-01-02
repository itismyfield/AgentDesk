use super::*;

#[tokio::test]
async fn codex_login_waits_for_new_input_and_a_rejected_setting_waits_for_a_change() {
    let cases = [
        (8_834_614, -32602, false),
        (8_834_615, -32000, false),
        (8_834_617, -32602, true),
    ];
    rejected_inputs(&cases, false).await;
}

#[tokio::test]
async fn codex_model_reset_resumes_rejected_message_without_new_input() {
    rejected_inputs(&[(8_834_616, -32602, false)], true).await;
}

async fn rejected_inputs(cases: &[(u64, i32, bool)], reset: bool) {
    use crate::domain::ids::ChannelId;
    use crate::services::chat::actions::provider_settings::update_channel_model_override;
    use crate::services::chat::queue::cancel_backstop_test_support::set_owner_wake_for_tests;
    use crate::services::chat::{
        agy_delivery::{
            LiveReplay, finish_recorded, producer::failed_recorded, projection::AgyProjection,
        },
        make_shared_data_for_tests,
    };
    use crate::services::turn_orchestrator::test_support::queue_item;

    let runtime = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let _home = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "CODEX_HOME",
        runtime.path(),
    );
    let _hosts = crate::config::session_hosts::force_for_test(None, &[]);
    for &(channel, code, project) in cases {
        within(async {
            let dialect = Dialect::Codex;
            let mut shared = make_shared_data_for_tests();
            Arc::get_mut(&mut shared).unwrap().provider = dialect.provider();
            let destination = ChannelId::new(channel);
            let save = async |model: Option<String>| {
                update_channel_model_override(
                    &shared,
                    "test-token",
                    destination,
                    &shared.provider,
                    model,
                )
                .await
                .unwrap()
            };
            let setting = code == -32602;
            if setting {
                assert!(save(Some("unavailable".into())).await.is_some());
            }
            let mailbox = shared.mailbox(destination);
            let context = shared.queue_persistence_context(&shared.provider);
            mailbox
                .v2_ensure_channel(&context, destination)
                .await
                .unwrap();
            let admit = async |id, text: &str| {
                let item = queue_item(channel, id, 7, 5, text);
                mailbox
                    .v2_admit_ticket(item, format!("fixture-{id}"))
                    .await
                    .unwrap();
            };
            let claim = async || {
                mailbox
                    .v2_request(|slot| {
                        let owner = slot.as_mut().unwrap();
                        let Some(front) = owner.front() else {
                            return Ok(None);
                        };
                        assert!(owner.grant_front(&front)?);
                        Ok(owner.claim_turn(front.1.message_id, &front))
                    })
                    .await
                    .unwrap()
            };
            let start = async || Stream::start_on(dialect, channel, Path::new("/tmp")).await;
            let mut stream = start().await;
            let key = stream.relay.key;
            let first = key.id.get();
            admit(first, "original").await;
            let front = claim().await.unwrap();
            let request = RecordedRequest {
                model: Some("unavailable"),
                prompt: &front.1.text,
                ..stream.relay.request(None)
            };
            let (done, _) = stream
                .turn(request, async |agent: &mut Agent| {
                    agent.greet().await;
                    let open = agent.peer.request("session/new").await;
                    agent.reply(open, agent.opened()).await;
                    let setting = agent.peer.request("session/set_config_option").await;
                    agent
                        .refuse(setting, json!({"code":code,"message":"Invalid params"}))
                        .await;
                })
                .await;
            let lease = TurnLease {
                key,
                revision: NonZeroU64::MIN,
            };
            let root = stream.root.path();
            let source = (stream.execution(), &[][..], None);
            let live =
                LiveReplay::reserve_recorded(root, &stream.gate, stream.epoch, lease, source, None)
                    .unwrap();
            let projection = AgyProjection(shared.clone());
            let (plan, live) = failed_recorded(done.unwrap_err(), live, &projection, None, project)
                .await
                .unwrap();
            drop(live);
            let wire = Wire::default();
            for seconds in [5_u64, 30, 120] {
                assert!(
                    finish_recorded(
                        root,
                        &stream.gate,
                        stream.epoch,
                        &plan,
                        &wire,
                        &Delivery,
                        &Settled
                    )
                    .await
                    .unwrap()
                );
                mailbox
                    .v2_request(move |slot| {
                        slot.as_mut()
                            .unwrap()
                            .tick(chrono::Utc::now().timestamp_millis() as u64 + seconds * 1000)
                    })
                    .await
                    .unwrap();
                assert!(claim().await.is_none());
            }
            let notices = contents(&wire);
            assert_eq!(notices.len(), 1, "{notices:?}");
            assert_eq!(notices[0].contains("로그인"), !setting);
            assert_eq!(notices[0].contains("설정을 바꾸면"), setting);
            if !reset {
                admit(first + 1, "followup").await;
            }
            if setting {
                assert!(claim().await.is_none());
                assert!(save(Some("unavailable".into())).await.is_none());
                assert!(claim().await.is_none());
                let wake = Arc::new(tokio::sync::Notify::new());
                let sent = wake.clone();
                let previous = set_owner_wake_for_tests(
                    destination,
                    Some(Arc::new(move || sent.notify_one())),
                );
                assert!(save(Some("fixture".into())).await.is_some());
                assert!(save(None).await.is_some());
                wake.notified().await;
                set_owner_wake_for_tests(destination, previous);
            }
            let expected = &["reply original", "reply followup"][..2 - usize::from(reset)];
            let mut replies = Vec::new();
            for _ in 0..expected.len() {
                let front = claim().await.unwrap();
                let mut next = start().await;
                let request = RecordedRequest {
                    key: TurnKey {
                        id: NonZeroU64::new(front.1.message_id).unwrap(),
                        ..next.relay.key
                    },
                    prompt: &front.1.text,
                    ..next.relay.request(None)
                };
                let key = request.key;
                let (done, _) = next
                    .turn(request, async |agent: &mut Agent| {
                        let prompt = agent.open().await;
                        agent.say(&format!("reply {}", front.1.text)).await;
                        agent.end(prompt).await;
                    })
                    .await;
                done.unwrap();
                let prompt = snapshot(&next.relay, key);
                replies.extend(seal(next.root.path(), &prompt, None).2);
                mailbox
                    .v2_request(move |slot| {
                        let owner = slot.as_mut().unwrap();
                        owner
                            .hand_off_claimed((&front, owner.claim_number()), 0)
                            .map_err(String::from)
                    })
                    .await
                    .unwrap();
            }
            assert_eq!(replies, expected);
            assert!(claim().await.is_none());
        })
        .await;
    }
}

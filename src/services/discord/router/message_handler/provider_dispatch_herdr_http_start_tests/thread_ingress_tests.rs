use super::*;

const THREAD_PARENT: u64 = CHANNEL + 1;
const COLD_THREAD: u64 = CHANNEL + 2;
const FOREIGN_THREAD: u64 = CHANNEL + 3;
const FOREIGN_PARENT: u64 = CHANNEL + 4;

struct HostingFixture {
    previous: crate::config::Config,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl HostingFixture {
    fn new() -> Self {
        let lock = crate::services::provider_hosting::TEST_CONFIG_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let previous = crate::config_live_reload::current()
            .map(|config| (*config).clone())
            .unwrap_or_default();
        Self {
            previous,
            _lock: lock,
        }
    }

    fn install(&self) {
        let config = crate::config_live_reload::current().unwrap();
        crate::services::provider_hosting::install_provider_hosting_config(&config);
        let select =
            crate::services::provider_hosting::resolve_provider_session_selection_with_channel;
        assert!(!select(&ProviderKind::Claude, true, None).requested_tui_hosting);
        assert!(select(&ProviderKind::Claude, true, Some(CHANNEL)).requested_tui_hosting);
    }
}

impl Drop for HostingFixture {
    fn drop(&mut self) {
        crate::services::provider_hosting::install_provider_hosting_config(&self.previous);
    }
}

async fn thread_app(fx: &Fixture, intake: &Intake) -> Router {
    intake.mock.allow_channel(THREAD_PARENT);
    intake.mock.add_thread(CHANNEL, THREAD_PARENT);
    intake.mock.add_thread(COLD_THREAD, THREAD_PARENT);
    intake.mock.add_thread(FOREIGN_THREAD, FOREIGN_PARENT);
    intake.mock.allow_channel(FOREIGN_PARENT);
    intake.shared.settings.write().await.allowed_channel_ids =
        [THREAD_PARENT].into_iter().collect();
    crate::db::agents::insert_agent_channels_for_tests(
        &fx.pool,
        "busy-entry",
        Some(THREAD_PARENT_NAME),
        None,
    )
    .await;
    app(fx, intake).await
}

#[test]
fn external_thread_http_start_and_deliver_use_live_child_pg() {
    use crate::services::discord::response_sanitizer::{PromptSection, RUNTIME_GUIDE_HEADER};

    let fx = Fixture::new("thread-http-live", None);
    let launcher = Arc::new(Launcher::default());
    let (_, started) = reconnect::launch(&fx, &launcher);
    let before = fx.rig.sends().len();
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let hosting = HostingFixture::new();
    let intake = Intake::new_thread(&fx, &started, THREAD_PARENT);
    hosting.install();
    let guide = crate::config::runtime_root()
        .unwrap()
        .join("prompts/agentdesk-runtime-guide.md");
    std::fs::create_dir_all(guide.parent().unwrap()).unwrap();
    std::fs::write(guide, "Thread guide.{{#if channel.cards}} Cards on.{{/if}}").unwrap();
    let mut config = (*crate::config_live_reload::current().unwrap()).clone();
    config.agents[0].kind = Some(crate::config::AgentKind::Secretary);
    let mut parent = config.agents[0].channels.get("claude").unwrap().clone();
    parent.a2ui_enabled = true;
    config.agents[0].channels.insert("claude", parent);
    crate::config_live_reload::install(config);
    let heads = answer_input(&fx, &intake, &started);
    intake.runtime.block_on(async {
        let app = thread_app(&fx, &intake).await;
        let cases = [
            (11, "start"),
            (11, "deliver"),
            (12, "start"),
            (12, "deliver"),
            (10, "start"),
            (10, "deliver"),
        ];
        for (i, (kind, endpoint)) in cases.into_iter().enumerate() {
            intake.mock.add_thread_kind(CHANNEL, THREAD_PARENT, kind);
            let origin = format!("external-thread-{kind}-{endpoint}");
            let result = call_target(&app, endpoint, &origin, "imessage", Some(CHANNEL)).await;
            assert_eq!(result.0, StatusCode::OK, "{endpoint}: {}", result.1);
            completed(&intake, i + 1).await;
            let sends = fx.rig.sends();
            assert_eq!(sends.len(), before + 2 * (i + 1));
            assert!(
                sends[before + 2 * i]["text"]
                    .as_str()
                    .unwrap()
                    .contains(INPUT)
            );
            assert_eq!(sends[before + 2 * i]["pane_id"], PANE);
            assert_eq!(sends[before + 2 * i + 1]["pane_id"], PANE);
            assert_eq!(sends[before + 2 * i + 1]["keys"], json!(["enter"]));
            assert_eq!(
                heads.lock().unwrap()[2 * i]["original"]["channel_id"],
                CHANNEL
            );
            if endpoint == "deliver" {
                assert_eq!(result.1["channel_id"], CHANNEL.to_string());
                intake
                    .shared
                    .restart
                    .reconcile_done
                    .store(false, Ordering::Release);
                let replay = call_target(&app, endpoint, &origin, "imessage", Some(CHANNEL)).await;
                assert_eq!(
                    replay, result,
                    "a replay does not reacquire child execution"
                );
                assert_eq!(fx.rig.sends().len(), before + 2 * (i + 1));
                intake
                    .shared
                    .restart
                    .reconcile_done
                    .store(true, Ordering::Release);
            }
        }
        let card_guide =
            PromptSection::RuntimeGuide.frame(&format!("{RUNTIME_GUIDE_HEADER}\nThread guide. Cards on."));
        let recorded = async || -> Vec<(String, Option<String>, Option<String>, bool)> {
            sqlx::query_as(
                "SELECT t.channel_id, t.thread_id, t.thread_title,
                        EXISTS (SELECT 1 FROM prompt_manifest_layers l
                                 WHERE l.manifest_id = m.id
                                   AND l.layer_name = 'agentdesk_runtime_guide'
                                   AND l.content_sha256 = encode(sha256(convert_to($1, 'UTF8')), 'hex'))
                   FROM turns t JOIN prompt_manifests m USING (turn_id)
                  WHERE t.duration_ms IS NOT NULL
                    AND array_to_string(t.consumed_origin_ids, ' ') LIKE '%external-thread-%'",
            )
            .bind(&card_guide)
            .fetch_all(&fx.pool)
            .await
            .unwrap()
        };
        let rows = tokio::time::timeout(LIMIT, async {
            loop {
                let rows = recorded().await;
                if rows.len() == cases.len() {
                    break rows;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("thread turns recorded");
        for row in rows {
            assert_eq!(
                row,
                (
                    THREAD_PARENT.to_string(),
                    Some(CHANNEL.to_string()),
                    Some("busy-thread".into()),
                    true
                )
            );
        }
        let policies: (i64, i64) = sqlx::query_as(
            "SELECT COUNT(*) FILTER (WHERE l.layer_name = 'secretary_policy'),
                    COUNT(*) FILTER (WHERE l.full_content LIKE '%접수를 알린%')
               FROM turns t JOIN prompt_manifests m USING (turn_id)
               JOIN prompt_manifest_layers l ON l.manifest_id = m.id
              WHERE array_to_string(t.consumed_origin_ids, ' ') LIKE '%external-thread-%'",
        )
        .fetch_one(&fx.pool)
        .await
        .unwrap();
        assert_eq!(
            policies,
            (cases.len() as i64, 0),
            "an API turn keeps the secretary policy without the human acknowledgement"
        );
        assert!(intake.posts.to(THREAD_PARENT).is_empty());
        assert_eq!(launcher.creates.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn rowless_writer_thread_first_input_releases_after_writer_resumes_pg() {
    use crate::services::discord::router::message_handler::provider_dispatch as dispatch;

    let fx = Fixture::new("thread-first-input", None);
    let (_, started) = reconnect::launch(&fx, &Arc::new(Launcher::default()));
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let hosting = HostingFixture::new();
    let intake = Intake::new_thread(&fx, &started, THREAD_PARENT);
    hosting.install();
    answer_input(&fx, &intake, &started);
    intake.runtime.block_on(async {
        let _app = thread_app(&fx, &intake).await;
        let front = intake.front().await;
        let (entered, release) = dispatch::OwnerTurn::pause_late(CHANNEL);
        let start = tokio::spawn(dispatch::start_idle_for_test(
            intake.shared.clone(),
            ChannelId::new(CHANNEL),
            front,
        ));
        crate::test_support::wait::recv_within(&entered, LIMIT);
        intake.writer_gate.uncertain_for_test();
        assert!(cutover::owns_output(CHANNEL) && !host::channel_accepts(CHANNEL));
        release.send(()).unwrap();
        let submitted = tokio::time::timeout(LIMIT, start).await;
        intake.writer_gate.acquired();
        submitted.unwrap().unwrap().unwrap();
        completed(&intake, 1).await;
        assert_eq!(
            intake.shared.restart.global_active.load(Ordering::SeqCst),
            0
        );
        assert!(intake.posts.to(THREAD_PARENT).is_empty());
    });
}

#[test]
fn cold_thread_http_start_resumes_when_writer_recovers_pg() {
    let fx = Fixture::new("cold-thread-writer", None);
    let (_, started) = reconnect::launch(&fx, &Arc::new(Launcher::default()));
    let _registry = fx.rig.registry_on_this_thread();
    let _admission = open_admission();
    let hosting = HostingFixture::new();
    let intake = Intake::thread(&fx, &started, THREAD_PARENT, false);
    hosting.install();
    answer_input(&fx, &intake, &started);
    intake.runtime.block_on(async {
        let app = thread_app(&fx, &intake).await;
        intake
            .shared
            .core
            .lock()
            .await
            .sessions
            .remove(&ChannelId::new(CHANNEL));
        intake.writer_gate.uncertain_for_test();
        let (status, body) = call_target(
            &app,
            "start",
            "cold-thread-writer",
            "imessage",
            Some(CHANNEL),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["status"], "accepted");
        tokio::time::timeout(LIMIT, async {
            use discord::queue_io::input_owner::held_watch;
            while !held_watch::has_watch(CHANNEL) || held_watch::armed(CHANNEL) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("writer hold under observation");
        intake.writer_gate.acquired();
        completed(&intake, 1).await;
        assert!(intake.posts.to(THREAD_PARENT).is_empty());
    });
}

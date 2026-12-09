pub(in crate::services::discord) use super::test_support::row;
use super::*;
use crate::services::discord::gateway::GatewayFuture;
use crate::services::discord::serenity::MessageId;
use std::sync::atomic::{AtomicBool, Ordering};

pub(in crate::services::discord) struct Isolation {
    _guards: [crate::config::TestEnvVarGuard; 2],
    _live: crate::config_live_reload::TestLiveGuard,
    _root: tempfile::TempDir,
}

impl Isolation {
    pub(in crate::services::discord) fn new() -> Self {
        let live = crate::config_live_reload::test_live_guard(
            crate::config::test_env_lock::acquire_shared_test_env_lock(),
        );
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config.yaml");
        std::fs::write(&config, "server: {}\n").unwrap();
        let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
        let guards = [
            set("AGENTDESK_ROOT_DIR", root.path()),
            set("AGENTDESK_CONFIG", &config),
        ];
        crate::config_live_reload::install(crate::config::Config::default());
        Self {
            _guards: guards,
            _live: live,
            _root: root,
        }
    }
}

#[derive(Default)]
pub(in crate::services::discord) struct Gateway {
    pub(in crate::services::discord) sent: Mutex<Vec<String>>,
    pub(in crate::services::discord) edited: Mutex<Vec<String>>,
    silenced: Mutex<Vec<bool>>,
    fail: AtomicBool,
    pending: AtomicBool,
}

impl Gateway {
    pub(in crate::services::discord) fn posts(&self) -> Vec<String> {
        self.sent.lock().unwrap().clone()
    }
}

impl TurnGateway for Gateway {
    fn send_message<'a>(
        &'a self,
        channel: ChannelId,
        content: &'a str,
    ) -> GatewayFuture<'a, Result<MessageId, String>> {
        Box::pin(async move {
            self.sent.lock().unwrap().push(content.into());
            let silenced =
                crate::services::discord::outbound::notification_policy::scoped_suppresses;
            self.silenced.lock().unwrap().push(silenced(channel.get()));
            if self.pending.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            if self.fail.load(Ordering::SeqCst) {
                Err("uncertain response".into())
            } else {
                Ok(MessageId::new(100))
            }
        })
    }
    fn edit_message<'a>(
        &'a self,
        _: ChannelId,
        _: MessageId,
        text: &'a str,
    ) -> GatewayFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.edited.lock().unwrap().push(text.into());
            Ok(())
        })
    }
    fn replace_message_with_outcome<'a>(
        &'a self,
        _: ChannelId,
        _: MessageId,
        _: &'a str,
    ) -> GatewayFuture<'a, Result<super::super::formatting::ReplaceLongMessageOutcome, String>>
    {
        Box::pin(async { panic!("summary cannot replace an assistant body") })
    }
    fn schedule_retry_with_history<'a>(
        &'a self,
        _: ChannelId,
        _: MessageId,
        _: &'a str,
    ) -> GatewayFuture<'a, ()> {
        Box::pin(async { panic!("summary cannot schedule a provider retry") })
    }
    fn dispatch_queued_turn<'a>(
        &'a self,
        _: ChannelId,
        _: &'a super::super::Intervention,
        _: &'a str,
        _: bool,
        _: Option<Arc<crate::services::turn_orchestrator::DispatchLease>>,
    ) -> GatewayFuture<'a, Result<(), String>> {
        Box::pin(async { panic!("summary cannot dispatch a turn") })
    }
    fn validate_live_routing<'a>(&'a self, _: ChannelId) -> GatewayFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn requester_mention(&self) -> Option<String> {
        None
    }
    fn can_chain_locally(&self) -> bool {
        false
    }
    fn bot_owner_provider(&self) -> Option<ProviderKind> {
        Some(ProviderKind::Claude)
    }
}

fn summary(channel: u64, user: u64, nonce: &str) -> LiveSummary {
    LiveSummary::bridge(
        ChannelId::new(channel),
        &row(channel, user, nonce),
        0,
        Outcome::Completed,
        None,
    )
}

#[tokio::test]
async fn captured_claude_session_quota_reaches_the_legacy_summary() {
    use crate::services::claude_tui::hook_bundle::statusline::{record_dir, record_path};
    let _isolation = Isolation::new();
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let channel = 7_319_002;
    let session = uuid::Uuid::new_v4().to_string();
    let root = record_dir();
    std::fs::create_dir_all(&root).unwrap();
    let path = record_path(&root, &session);
    let now = chrono::Utc::now();
    std::fs::write(
        &path,
        serde_json::json!({"session_id":session,"rate_limits":{
            "five_hour":{"used_percentage":24,"resets_at":now.timestamp()+18000}
        },"model":{"display_name":"Opus 4.6"},"effort":{"level":"high"},"fast_mode":true})
        .to_string(),
    )
    .unwrap();
    let mut state = row(channel, 1, "statusline-legacy");
    state.session_id = Some(session.clone());
    let snapshot = LiveSummary::bridge(
        ChannelId::new(channel),
        &state,
        0,
        Outcome::Completed,
        Some(1000),
    );
    assert_eq!(snapshot.session_id.as_deref(), Some(session.as_str()));
    let shared = super::super::make_shared_data_for_tests();
    let watcher = LiveSummary::watcher(
        &shared,
        Some(snapshot.key),
        Some(&state),
        false,
        Outcome::Completed,
    )
    .unwrap();
    assert_eq!(watcher.session_id.as_deref(), Some(session.as_str()));
    state.session_id = Some("successor-session".into());
    assert_eq!(state.session_id.as_deref(), Some("successor-session"));
    assert_eq!(snapshot.session_id.as_deref(), Some(session.as_str()));
    let gateway = Gateway::default();
    post_live(&gateway, &ProviderKind::Claude, snapshot).await;
    let posts = gateway.posts();
    let _ = std::fs::remove_file(path);
    assert_eq!(posts.len(), 1);
    assert!(posts[0].starts_with("-# ⏱️ 1초 ("), "{posts:?}");
    assert!(
        posts[0].contains(" · Opus 4.6 (high, fast)\n-# 5h 24% ("),
        "{posts:?}"
    );
}

#[tokio::test]
async fn selected_profile_usage_reaches_the_legacy_summary_without_a_quota_query() {
    use futures::FutureExt;
    let _isolation = Isolation::new();
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let channel = 7_271_002;
    let mut state = row(channel, 1, "quota-boundary");
    state.started_at = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let overlay =
        super::super::org_schema::spawn_auth_overlay(ProviderKind::Codex, Some(channel)).unwrap();
    let now = chrono::Utc::now();
    let data = serde_json::json!({"buckets":[
        {"name":"5h","used":15,"limit":100,"reset":now.timestamp()+18000},
        {"name":"7d","used":38,"limit":100,"reset":now.timestamp()+604800}
    ]})
    .to_string();
    quota::publish("codex", &overlay.profile_id, &data, now.timestamp());
    struct Cleanup(String);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            quota::publish("codex", &self.0, "{}", chrono::Utc::now().timestamp());
        }
    }
    let _cleanup = Cleanup(overlay.profile_id);
    let summary = LiveSummary::bridge(
        ChannelId::new(channel),
        &state,
        0,
        Outcome::Completed,
        Some(1000),
    );
    let gateway = Gateway::default();
    post_live(&gateway, &ProviderKind::Codex, summary).await;
    let posts = gateway.posts();
    assert_eq!(posts.len(), 1);
    assert!(posts[0].contains("\n-# 5h 15% ("), "{posts:?}");
    assert!(posts[0].contains(" · 7d 38% ("), "{posts:?}");
    let mut contended_state = row(channel, 2, "quota-contended");
    contended_state.started_at = state.started_at.clone();
    let summary = LiveSummary::bridge(
        ChannelId::new(channel),
        &contended_state,
        0,
        Outcome::Completed,
        Some(1000),
    );
    let delivered = quota::with_locked_quota_cache(|| {
        post_live(&gateway, &ProviderKind::Codex, summary).now_or_never()
    });
    assert!(
        delivered.is_some(),
        "Legacy summary waited for the quota writer"
    );
    let posts = gateway.posts();
    assert!(posts[1].starts_with("-# ⏱️ 1초 ("));
    assert_eq!(posts[1].lines().count(), 1);
}

#[test]
fn latch_retains_pending_attempts_and_bounds_finished_entries_by_ttl_and_capacity() {
    let mut latch = Latch::default();
    let now = Instant::now();
    let pending = summary(586_001, 1, "pending").key;
    assert!(latch.take(pending, now));
    for id in 2..=CAP as u64 {
        assert!(latch.take(summary(586_001, id, "done").key, now));
    }
    assert!(!latch.take(summary(586_001, CAP as u64 + 1, "full").key, now + TTL));
    assert_eq!(latch.0.len(), CAP);
    assert!(!latch.take(pending, now + TTL));
    let done = summary(586_001, 2, "done").key;
    latch.finish(done, now);
    assert!(latch.take(summary(586_001, CAP as u64 + 1, "full").key, now));
    assert!(latch.0.contains_key(&pending.exact_key()));
    let mut expired = Latch::default();
    assert!(expired.take(done, now));
    expired.finish(done, now);
    assert!(!expired.take(done, now + TTL - Duration::from_nanos(1)));
    assert!(expired.take(done, now + TTL));
}

#[test]
fn latch_keeps_distinct_zero_id_sources_and_episode_nonces_separate() {
    let mut first = row(586_002, 0, "first");
    first.output_path = Some("/fixture/a.jsonl".into());
    let mut second = first.clone();
    second.output_path = Some("/fixture/b.jsonl".into());
    let mut third = first.clone();
    third.turn_nonce = Some("third".into());
    let mut latch = Latch::default();
    for state in [&first, &second, &third] {
        let key =
            LiveSummary::bridge(ChannelId::new(586_002), state, 0, Outcome::Completed, None).key;
        assert!(latch.take(key, Instant::now()));
        assert!(!latch.take(key, Instant::now()));
    }
    assert_eq!(latch.0.len(), 3);
}

#[tokio::test(flavor = "current_thread")]
async fn uncertain_or_cancelled_sends_are_consumed_without_a_second_producer_retry() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    for pending in [false, true] {
        let gateway = Gateway::default();
        gateway.fail.store(!pending, Ordering::SeqCst);
        gateway.pending.store(pending, Ordering::SeqCst);
        let summary = summary(586_003 + u64::from(pending), 1, "attempt");
        let mut attempt = Box::pin(post_live(&gateway, &ProviderKind::Claude, summary.clone()));
        if pending {
            assert!(futures::poll!(&mut attempt).is_pending());
            drop(attempt);
        } else {
            attempt.await;
        }
        gateway.fail.store(false, Ordering::SeqCst);
        gateway.pending.store(false, Ordering::SeqCst);
        post_live(&gateway, &ProviderKind::Claude, summary).await;
        assert_eq!(gateway.posts(), ["-# ✅ 완료"]);
        assert!(gateway.edited.lock().unwrap().is_empty());
    }
}

// Antigravity's legacy duration footer pushed on every turn in a secretary channel.
#[tokio::test(flavor = "current_thread")]
async fn legacy_duration_footer_posts_silently_in_a_secretary_channel() {
    let _isolation = Isolation::new();
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let mut config = crate::config::Config::default();
    config.discord.secretary_channels = vec!["586007".into()];
    crate::config_live_reload::install(config);
    let gateway = Gateway::default();
    post_live(
        &gateway,
        &ProviderKind::Antigravity,
        summary(586_007, 1, "agy"),
    )
    .await;
    assert_eq!(gateway.posts().len(), 1);
    assert_eq!(*gateway.silenced.lock().unwrap(), [true]);
}

#[cfg(unix)]
#[tokio::test]
async fn secretary_channel_posts_body_footer_and_tool_card_without_flags() {
    use crate::services::discord::krx_tui_o_test_host::repost_io_support::{Mock, reply};
    use crate::services::discord::outbound::o_writer_io::GatewayPort;
    use crate::services::tui_o::shadow::UnitKind;
    use crate::services::tui_o::writer::deliver::{ChannelWriter, Step};
    use crate::services::tui_o::writer::pieces::Derived;
    use crate::services::tui_o::writer::test_support::{Harness, piece};
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    use serde_json::{Value, json};

    let _isolation = Isolation::new();
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let channel = 586_010;
    let mut config = crate::config::Config::default();
    config.discord.secretary_channels = vec![channel.to_string()];
    crate::config_live_reload::install(config);

    let (card, body) = ("🔧 Bash", "The service is ready.");
    let replies = [card, body, ""].into_iter().enumerate().map(|(index, content)| {
        let created = json!({
            "id": (9001 + index).to_string(), "channel_id": channel.to_string(),
            "content": content, "timestamp": "2026-12-10T00:00:00+00:00",
            "author": {"id": "42", "username": "bot", "discriminator": "0001", "avatar": null, "bot": true},
            "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
            "mention_roles": [], "attachments": [], "embeds": [], "pinned": false, "type": 0
        });
        reply("200 OK", &[], &created.to_string())
    });
    let mock = Mock::start(replies.collect()).await;
    let http = Arc::new(
        serenity::HttpBuilder::new("fixture-token")
            .proxy(mock.base.clone())
            .ratelimiter_disabled(true)
            .build(),
    );
    let harness = Harness::build_channel(channel, |_| Vec::new());
    harness.gate.acquired();
    let mut writer = ChannelWriter::new(
        harness.channel(),
        harness.gate.clone(),
        Arc::new(GatewayPort::new(http.clone(), 42)),
        harness.lease.clone(),
        harness.alarms.clone(),
    );
    let mut item = piece("tool-call#card", card);
    let Derived::Piece(work) = &mut item else {
        unreachable!();
    };
    work.unit_key.channel_id = channel;
    work.unit_key.kind = UnitKind::Tool;
    assert_eq!(
        await_within(writer.deliver(&item), WAIT_CAP).await,
        Step::Done
    );

    let channel_id = ChannelId::new(channel);
    let gateway = DiscordGateway::new(
        http,
        super::super::make_shared_data_for_tests(),
        ProviderKind::Claude,
        None,
    );
    await_within(gateway.send_message(channel_id, body), WAIT_CAP)
        .await
        .unwrap();
    let mut footer = summary(channel, 1, "duration");
    footer.elapsed_ms = Some(1000);
    await_within(post_live(&gateway, &ProviderKind::Claude, footer), WAIT_CAP).await;

    let requests = mock.requests();
    assert_eq!(requests.len(), 3, "{requests:?}");
    let posts: Vec<Value> = requests
        .iter()
        .map(|(path, payload)| {
            assert!(
                path.ends_with(&format!("/channels/{channel}/messages")),
                "{path}"
            );
            serde_json::from_slice(payload).unwrap()
        })
        .collect();
    assert_eq!(posts[0]["content"], card);
    assert_eq!(posts[1]["content"], body);
    assert!(posts[2]["content"].as_str().unwrap().starts_with("-# ⏱️ "));
    let flags: Vec<_> = posts
        .iter()
        .map(|post| post.get("flags").map_or(0, |flags| flags.as_u64().unwrap()))
        .collect();
    assert_eq!(
        flags,
        [0, 0, 0],
        "flags for the tool card, body, and footer"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn o_ownership_and_unknown_identity_suppress_summary_without_consuming_legacy_latch() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    let gateway = Gateway::default();
    let summary = summary(586_005, 1, "ownership");
    {
        let _boot =
            crate::services::tui_o::cutover::test_override::force_channels(&[(586_005, ClaudeTui)]);
        post_live(&gateway, &ProviderKind::Claude, summary.clone()).await;
        let mut unknown = summary.clone();
        unknown.output_claim = BodyClaim::new(586_005, None);
        post_live(&gateway, &ProviderKind::Claude, unknown).await;
        assert!(gateway.posts().is_empty());
    }
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    post_live(&gateway, &ProviderKind::Claude, summary).await;
    assert_eq!(gateway.posts(), ["-# ✅ 완료"]);
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn process_thread_summary_reuses_verified_output_scope_without_halting_writer() {
    use crate::services::tui_o::{
        alarm::health_reasons,
        cutover::{record_thread_child, test_override},
    };

    let _isolation = Isolation::new();
    let (parent, channel) = (586_008, 586_009);
    let _boot = test_override::force_channels(&[(parent, RuntimeHandoffKind::CodexTui)]);
    let thread = serde_json::from_value(serde_json::json!({
        "id": channel.to_string(), "parent_id": parent.to_string(), "type": 11, "name": "result"
    }))
    .unwrap();
    assert!(record_thread_child(&thread, false));
    let mut state = row(channel, 1, "verified-process-turn");
    state.provider = "codex".into();
    state.pin_process_thread(parent).unwrap();
    let gateway = Gateway::default();
    let summary = LiveSummary::bridge(ChannelId::new(channel), &state, 0, Outcome::Completed, None);
    post_live(&gateway, &ProviderKind::Codex, summary.clone()).await;
    post_live(&gateway, &ProviderKind::Codex, summary).await;
    assert_eq!(gateway.posts(), ["-# ✅ 완료"]);
    assert!(!health_reasons().contains(&format!("tui_o:halted:{channel}")));

    state.turn_nonce = Some("unrelated-turn".into());
    let summary = LiveSummary::bridge(ChannelId::new(channel), &state, 0, Outcome::Completed, None);
    post_live(&gateway, &ProviderKind::Codex, summary).await;
    assert_eq!(gateway.posts(), ["-# ✅ 완료"]);
}

#[test]
fn native_terminal_outcome_uses_cancel_then_failure_without_treating_tool_failure_as_turn_failure()
{
    for (native, cancelled, expected) in [
        (
            r#"{"type":"result","is_error":true}"#,
            false,
            Outcome::Failed,
        ),
        (
            r#"{"type":"assistant","isApiErrorMessage":true}"#,
            false,
            Outcome::Failed,
        ),
        (
            "{\"type\":\"assistant\",\"isApiErrorMessage\":true}\n{\"type\":\"assistant\"}",
            false,
            Outcome::Completed,
        ),
        (
            r#"{"type":"user","message":{"content":[{"type":"tool_result","is_error":true}]}}"#,
            false,
            Outcome::Completed,
        ),
        (
            r#"{"type":"result","is_error":true}"#,
            true,
            Outcome::Cancelled,
        ),
    ] {
        let mut facts = WatcherOutcome::default();
        for line in native.lines() {
            facts.observe(&serde_json::from_str(line).unwrap());
        }
        assert_eq!(
            if cancelled {
                Outcome::Cancelled
            } else {
                facts.outcome()
            },
            expected
        );
    }
}

#[cfg(unix)]
#[test]
fn watcher_snapshot_uses_the_captured_episode_and_rejects_a_successor_row() {
    let _isolation = Isolation::new();
    let shared = super::super::make_shared_data_for_tests();
    let mut first = row(586_006, 0, "captured");
    first.tmux_session_name = Some("fixture-summary".into());
    let key =
        crate::services::discord::tmux::tmux_watcher::completion_producer::watcher_completion_key(
            &shared,
            ChannelId::new(586_006),
            Some(&first),
            "fixture-summary",
            30,
        )
        .unwrap();
    assert!(
        LiveSummary::watcher(&shared, Some(key), Some(&first), false, Outcome::Completed).is_some()
    );
    let mut successor = first.clone();
    successor.turn_nonce = Some("successor".into());
    crate::services::discord::inflight::save_inflight_state(&successor).unwrap();
    assert!(
        LiveSummary::watcher(&shared, Some(key), Some(&first), false, Outcome::Completed).is_some()
    );
    assert!(
        LiveSummary::watcher(
            &shared,
            Some(key),
            Some(&successor),
            false,
            Outcome::Completed
        )
        .is_none()
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn real_watcher_producer_posts_body_then_one_summary_for_retired_flags_and_terminal_outcomes()
{
    let _isolation = Isolation::new();
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let mut channel = 586_201;
    for single in [false, true] {
        for (native, expected) in [
            (
                "{\"type\":\"result\",\"is_error\":false}\n",
                "-# ✅ · 📦 45%",
            ),
            (
                "{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"[Request interrupted by user]\"}]}}\n",
                "-# ⏹ 중단 · 📦 45%",
            ),
            (
                "{\"type\":\"result\",\"is_error\":true}\n",
                "-# ⚠️ 오류 · 📦 45%",
            ),
        ] {
            let shared = super::super::make_shared_data_for_tests();
            let channel_id = ChannelId::new(channel);
            let _mailbox = shared.mailbox(channel_id);
            shared
                .ui
                .placeholder_live_events
                .set_context_panel_usage(channel_id, None, 100, 200, 150, 1000, 80);
            let mut state = row(channel, 0, "watcher");
            state.tmux_session_name = Some("fixture-summary".into());
            let key = crate::services::discord::tmux::tmux_watcher::completion_producer::watcher_completion_key(
                    &shared,
                    channel_id,
                    Some(&state),
                    "fixture-summary",
                    30,
                )
                .unwrap();
            let summary = LiveSummary::watcher(
                &shared,
                Some(key),
                Some(&state),
                false,
                parsed_watcher_outcome(native).0.outcome(),
            )
            .unwrap();
            let recorder = super::super::recovery_engine::o_cut_recorder::start(channel).await;
            let gateway = DiscordGateway::new(
                recorder.http.clone(),
                shared.clone(),
                ProviderKind::Claude,
                None,
            );
            let body = super::super::formatting::build_streaming_placeholder_text(
                "answer",
                "⠸ 계속 처리 중",
            );
            gateway.send_message(channel_id, &body).await.unwrap();
            let mode = super::super::single_message_panel::footer_mode_enabled(single);
            assert!(!mode);
            let mut spin = 0;
            let mut last = String::new();
            for _ in 0..2 {
                crate::services::discord::tmux::tmux_watcher::completion_producer::complete_watcher_terminal_footer_or_status_panel_with_sniffer(
                &recorder.http,&shared,channel_id,&ProviderKind::Claude,0,mode,&mut spin,None,None,"answer",None,&mut last,None,None,|_|async{false},None,false,false,false,Some(summary.clone()),None,
            ).await;
            }
            assert_eq!(recorder.contents(), ["answer", expected], "single={single}");
            channel += 1;
        }
    }
}

#[cfg(unix)]
fn parsed_watcher_outcome(native: &str) -> (WatcherOutcome, String) {
    let mut buffer = native.to_string();
    let mut state = crate::services::session_backend::StreamLineState::new();
    let mut response = "answer".to_string();
    let mut tools = super::super::tmux::WatcherToolState::new();
    super::super::tmux::process_watcher_lines_for_turn(
        &mut buffer,
        &mut state,
        &mut response,
        &mut tools,
        Some(100),
        Some(100),
    );
    (tools.summary_outcome, buffer)
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn watcher_native_outcome_stops_at_the_consumed_turn_before_followup_errors_or_aborts() {
    let _isolation = Isolation::new();
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let followup = "{\"type\":\"user\",\"message\":{\"content\":\"next question\"}}\n{\"type\":\"result\",\"is_error\":true}\n{\"type\":\"user\",\"message\":{\"content\":\"[Request interrupted by user]\"}}\n";
    for (index, (own, outcome, expected)) in [
        ("{\"type\":\"result\",\"is_error\":false}\n", Outcome::Completed, "-# ✅ 완료"),
        ("{\"type\":\"result\",\"is_error\":true}\n", Outcome::Failed, "-# ⚠️ 오류"),
        ("{\"type\":\"assistant\",\"isApiErrorMessage\":true}\n{\"type\":\"result\",\"is_error\":false}\n", Outcome::Failed, "-# ⚠️ 오류"),
        ("{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"[Request interrupted by user]\"}]}}\n", Outcome::Cancelled, "-# ⏹ 중단"),
    ].into_iter().enumerate() {
        let native = format!("{own}{followup}");
        let (facts, remaining) = parsed_watcher_outcome(&native);
        assert_eq!(facts.outcome(), outcome);
        // User-boundary evidence is put back for the next turn; it still cancels this turn.
        assert_eq!(remaining, if outcome == Outcome::Cancelled { native.as_str() } else { followup });
        let channel = 586_300 + index as u64;
        let shared = super::super::make_shared_data_for_tests();
        let _mailbox = shared.mailbox(ChannelId::new(channel));
        let state = row(channel, 1, "parsed");
        let key = summary(channel, 1, "parsed").key;
        let snapshot = LiveSummary::watcher(&shared, Some(key), Some(&state), false, facts.outcome()).unwrap();
        let recorder = super::super::recovery_engine::o_cut_recorder::start(channel).await;
        let gateway = DiscordGateway::new(recorder.http.clone(), shared.clone(), ProviderKind::Claude, None);
        gateway.send_message(ChannelId::new(channel), "answer").await.unwrap();
        let mut spin = 0;
        let mut last = String::new();
        crate::services::discord::tmux::tmux_watcher::completion_producer::complete_watcher_terminal_footer_or_status_panel_with_sniffer(
            &recorder.http, &shared, ChannelId::new(channel), &ProviderKind::Claude, 0, false, &mut spin,
            None, None, "answer", None, &mut last, None, None, |_| async { false }, None,
            false, false, false, Some(snapshot), None,
        ).await;
        assert_eq!(recorder.contents(), ["answer", expected]);
    }
}

#[test]
fn future_watcher_start_is_omitted_before_submillisecond_duration_truncation() {
    let at = chrono::DateTime::parse_from_rfc3339("2026-10-19T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    assert_eq!(
        elapsed_since(at + chrono::Duration::nanoseconds(1), at),
        None
    );
    assert_eq!(
        elapsed_since(at, at + chrono::Duration::nanoseconds(1)),
        Some(0)
    );
    assert_eq!(
        elapsed_since(at, at + chrono::Duration::milliseconds(1234)),
        Some(1234)
    );
}

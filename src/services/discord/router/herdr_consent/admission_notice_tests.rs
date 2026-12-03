//! A durably held input whose consent card cannot be offered tells its author why, once.
use super::*;
use crate::services::discord::router::intake_dispatch::{
    self as intake, QueuedAdmissionDisposition,
};
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use crate::services::session_host::policy::{PeerSource, ProofCache, Unverified, diagnostics};
use crate::services::turn_orchestrator::QueuePersistenceContext;
use poise::serenity_prelude::{ChannelId, MessageId, UserId};
use std::sync::atomic::{AtomicUsize, Ordering};

const SOURCE: u64 = 8_917_101;
const SOCKET: &str = "/adk/herdr/agentdesk.sock";

struct Fixture {
    shared: Arc<SharedData>,
    http: Arc<serenity::Http>,
    state: discord_mock::DiscordMockState,
    server: tokio::task::JoinHandle<()>,
    _config: crate::config::TestEnvVarGuard,
    _routing: crate::config::TestEnvVarGuard,
    _env: crate::config::TestEnvVarGuard,
    _root: tempfile::TempDir,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}
impl Fixture {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let env = crate::config::set_agentdesk_root_for_test(root.path());
        let routing = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "ADK_INTAKE_ROUTING_MODE",
            "disabled".as_ref(),
        );
        let config_path = root.path().join("isolated.yaml");
        std::fs::write(&config_path, "server: {}\n").unwrap();
        let config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
            &config_path,
        );
        let state = discord_mock::DiscordMockState::new();
        let (proxy, _gateway, server) = discord_mock::start(state.clone()).await;
        let http = Arc::new(
            serenity::HttpBuilder::new("isolated-notice-token")
                .proxy(proxy)
                .ratelimiter_disabled(true)
                .build(),
        );
        Self {
            shared: crate::services::discord::make_shared_data_for_tests(),
            http,
            state,
            server,
            _config: config,
            _routing: routing,
            _env: env,
            _root: root,
        }
    }
    fn deps(&self) -> IntakeDeps<'_> {
        IntakeDeps {
            http: &self.http,
            shared: &self.shared,
            token: "isolated-notice-token",
            cache: None,
            ctx_for_chained_dispatch: None,
        }
    }
    fn queued(&self) -> Vec<u64> {
        self.queued_in(discord_mock::CHANNEL_ID)
    }
    fn queued_in(&self, channel: u64) -> Vec<u64> {
        crate::services::turn_orchestrator::load_channel_pending_queue_checked(
            &ProviderKind::Claude,
            &self.shared.token_hash,
            ChannelId::new(channel),
        )
        .unwrap()
        .0
        .iter()
        .map(|item| item.message_id.get())
        .collect()
    }
    /// Every original source still in durable custody, including ones merged into an earlier item.
    fn held_sources(&self) -> Vec<u64> {
        crate::services::turn_orchestrator::load_channel_pending_queue_checked(
            &ProviderKind::Claude,
            &self.shared.token_hash,
            ChannelId::new(discord_mock::CHANNEL_ID),
        )
        .unwrap()
        .0
        .iter()
        .flat_map(|item| item.source_message_queued_generations())
        .map(|source| source.message_id.get())
        .collect()
    }
    fn notices(&self) -> usize {
        self.state.local_note_posts.load(Ordering::SeqCst)
    }
    fn last_notice(&self) -> String {
        self.state.written_texts().pop().unwrap_or_default()
    }
    fn store_dir(&self) -> std::path::PathBuf {
        self._root.path().join("runtime/herdr_policy/consents")
    }
    /// Leaves an interrupted publication marker, which every consent store read refuses.
    fn interrupt_store(&self, digit: char) {
        use std::os::unix::fs::PermissionsExt;
        let dir = self.store_dir();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        for entry in std::fs::read_dir(&dir).unwrap() {
            std::fs::remove_file(entry.unwrap().path()).unwrap();
        }
        let marker = dir.join(format!("{}.pending", digit.to_string().repeat(64)));
        std::fs::write(marker, b"").unwrap();
    }
    /// Asserts no runtime path, raw or canonical, reaches `text`.
    fn assert_no_runtime_path(&self, text: &str) {
        let raw = self._root.path().to_path_buf();
        let canonical = raw.canonicalize().unwrap();
        for path in [raw, canonical] {
            let path = path.display().to_string();
            assert!(!text.contains(&path), "runtime path {path} in {text:?}");
        }
        assert!(!text.contains("herdr_policy"), "store path in {text:?}");
    }
    /// The live intake entry for `source`; returns the error text a command reply would carry.
    async fn live(&self, source: u64, checkpoints: &Arc<AtomicUsize>) -> Option<String> {
        self.live_in(discord_mock::CHANNEL_ID, source, checkpoints)
            .await
    }
    async fn live_in(
        &self,
        channel: u64,
        source: u64,
        checkpoints: &Arc<AtomicUsize>,
    ) -> Option<String> {
        let saved = checkpoints.clone();
        let request = IntakeRequest {
            intake_outbox_id: None,
            channel_id: ChannelId::new(channel),
            user_msg_id: MessageId::new(source),
            source_message_ids: vec![MessageId::new(source)],
            busy_followup_retry_user_msg_id: MessageId::new(source),
            request_owner: UserId::new(1),
            request_owner_name: "owner".into(),
            // Distinct text, so the mailbox never folds one source into another as a repeat.
            user_text: format!("original held prompt {source}"),
            reply_to_user_message: false,
            defer_watcher_resume: false,
            wait_for_completion: false,
            merge_consecutive: false,
            reply_context: None,
            has_reply_boundary: false,
            dm_hint: None,
            turn_kind: crate::services::discord::TurnKind::Foreground,
            preserve_on_cancel: true,
        };
        let submission = IntakeSubmission {
            provider: ProviderKind::Claude,
            request,
            origin: IntakeOrigin::LiveMessage,
            preserve_on_cancel: true,
            has_nonportable_uploads: false,
            attachments: Vec::new(),
            preloaded_uploads: Vec::new(),
            owner: None,
        };
        intake::dispatch_live_text_intake(&self.deps(), submission, move || {
            saved.fetch_add(1, Ordering::SeqCst);
        })
        .await
        .err()
        .map(|error| error.to_string())
    }
}

#[tokio::test(flavor = "current_thread")]
async fn foreign_o_input_waits_for_home() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::cluster::node_registry::SELF_INSTANCE_ID;
    use crate::services::discord::runtime_bootstrap::owner_execution;
    use crate::services::tui_o::{
        channel_policy::BootChannels, cutover::test_override, ownership::execution,
    };

    let mut f = Fixture::new().await;
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    f.shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let local = SELF_INSTANCE_ID
        .get()
        .map_or("notice-local", String::as_str);
    let remote = "notice-remote";
    let configured = discord_mock::CHANNEL_ID + 81;
    let pg_owned = configured + 1;
    let blocked = configured + 2;
    execution::tests::admission(&pool, "claude", pg_owned, remote).await;
    let config = pg_owned_o_config(pg_owned, local);
    let mut actual = Vec::new();
    for (case, channel) in [
        ("configured home", configured),
        ("PG owner", pg_owned),
        ("writer blocked", blocked),
    ] {
        let _boot = match channel {
            id if id == configured => test_override::force_foreign(&[(id, ClaudeTui)], remote),
            id if id == pg_owned => {
                test_override::force_boot(BootChannels::validate(&config).unwrap())
            }
            id => test_override::force_channels(&[(id, ClaudeTui)]),
        };
        if channel == pg_owned {
            owner_execution::prepare(&ProviderKind::Claude, Some(&pool)).await;
        }
        f.state.allow_channel(channel);
        let notices = f.notices();
        let checkpoints = Arc::new(AtomicUsize::new(0));
        let reply = f
            .live_in(channel, SOURCE + channel - configured + 10, &checkpoints)
            .await;
        actual.push((
            case,
            f.notices() - notices,
            checkpoints.load(Ordering::SeqCst),
            f.queued_in(channel),
            reply,
        ));
    }
    drop(f);
    pool.close().await;
    db.drop().await;
    assert_eq!(
        actual,
        vec![
            ("configured home", 0, 0, vec![], None),
            ("PG owner", 0, 0, vec![], None),
            ("writer blocked", 1, 0, vec![], None),
        ]
    );
}

fn pg_owned_o_config(channel: u64, local: &str) -> crate::config::Config {
    serde_json::from_value(serde_json::json!({
        "server": {},
        "cluster": {"enabled": true, "instance_id": local, "gateway_preferred_instance_id": local},
        "agents": [{"id": "pg-owned", "name": "fixture", "channels": {
            "claude": {"id": channel.to_string(), "runtime": "tui"}
        }}],
        "tui_o": {"writer": {"channels": [channel]}}
    }))
    .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn foreign_o_input_deadline_warns_once_and_owner_recovers_once_pg() {
    use crate::services::cluster::node_registry::SELF_INSTANCE_ID;
    use crate::services::discord::{catch_up, remote_o_hold, runtime_bootstrap::owner_execution};
    use crate::services::tui_o::{channel_policy::BootChannels, cutover, ownership::execution};
    use axum::http::Method;

    let mut f = Fixture::new().await;
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    f.shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let channel = discord_mock::CHANNEL_ID;
    let provider = ProviderKind::Claude;
    let local = SELF_INSTANCE_ID
        .get()
        .map_or("notice-local", String::as_str);
    let remote = "notice-remote";
    let _boot = cutover::test_override::force_boot(
        BootChannels::validate(&pg_owned_o_config(channel, local)).unwrap(),
    );
    execution::tests::admission(&pool, provider.as_str(), channel, remote).await;
    owner_execution::prepare(&provider, Some(&pool)).await;

    let now = chrono::Utc::now();
    let source = ((now.timestamp_millis() as u64 - 1_420_070_400_000) << 22) | 121;
    let checkpoint = Arc::new(AtomicUsize::new(0));
    let warning = serenity::ReactionType::Unicode("❗".into()).as_data();
    let path = format!("/api/v10/channels/{channel}/messages/{source}/reactions/{warning}/@me");
    let expired = now + chrono::Duration::minutes(3);
    assert!(f.live(source, &checkpoint).await.is_none());
    remote_o_hold::sweep(&f.http, &f.shared, &provider, now)
        .await
        .unwrap();
    assert!(f.state.reaction_requests(&path).is_empty());

    // Two deadline passes, with an intervening Discord re-delivery, still post one warning.
    remote_o_hold::sweep(&f.http, &f.shared, &provider, expired)
        .await
        .unwrap();
    assert!(f.live(source, &checkpoint).await.is_none());
    remote_o_hold::sweep(&f.http, &f.shared, &provider, expired)
        .await
        .unwrap();
    assert_eq!(f.state.reaction_requests(&path), [Method::PUT]);
    assert_eq!(checkpoint.load(Ordering::SeqCst), 0);
    assert!(f.held_sources().is_empty());
    assert_eq!(f.notices(), 0);

    // The owner gains the gateway while a second source is still within its wait.
    let early = source + 1;
    assert!(f.live(early, &checkpoint).await.is_none());
    let boot = cutover::boot_snapshot().unwrap();
    let permit = execution::read(&pool, provider.as_str(), channel, remote, || Ok(false))
        .await
        .unwrap();
    boot.install_execution(channel, Some(Ok(permit.unwrap())));
    let history = [source, early].map(|id| {
        let mut message =
            discord_mock::history_message_json(id, &format!("original held prompt {id}"), false);
        message["timestamp"] = serde_json::json!(now.to_rfc3339());
        message
    });
    f.state.replace_history(Vec::from(history));
    {
        let mut settings = f.shared.settings.write().await;
        settings.owner_user_id = Some(discord_mock::USER_ID);
        settings.allow_all_users = true;
    }
    crate::services::discord::runtime_store::save_last_message_id(
        provider.as_str(),
        channel,
        source - 1,
    );
    for _ in 0..2 {
        catch_up::catch_up_missed_messages(&f.http, &f.shared, &provider).await;
        assert_eq!(f.held_sources(), [source, early]);
    }

    crate::services::discord::turn_view_reconciler::note_intake_turn_completed_via_shared(
        &f.shared,
        ChannelId::new(channel),
        MessageId::new(source),
        &[early],
        f.shared.restart.current_generation,
        "o_turn_done",
    )
    .await;
    owner_execution::prepare(&provider, Some(&pool)).await;
    assert!(f.live(source, &checkpoint).await.is_none());
    remote_o_hold::sweep(&f.http, &f.shared, &provider, expired)
        .await
        .unwrap();
    remote_o_hold::sweep(&f.http, &f.shared, &provider, expired)
        .await
        .unwrap();
    assert_eq!(
        f.state.reaction_requests(&path),
        [Method::PUT, Method::DELETE]
    );
    let early_path =
        format!("/api/v10/channels/{channel}/messages/{early}/reactions/{warning}/@me");
    assert!(
        !f.state
            .reaction_requests(&early_path)
            .contains(&Method::PUT)
    );

    drop(boot);
    drop(f);
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn foreign_o_input_discovered_in_history_warns_once_pg() {
    use crate::db::turns::TerminalOutcome;
    use crate::services::cluster::node_registry::SELF_INSTANCE_ID;
    use crate::services::discord::{
        catch_up, inflight::InflightTurnState, receipt_settle, remote_o_hold,
        runtime_bootstrap::owner_execution, runtime_store,
    };
    use crate::services::tui_o::{channel_policy::BootChannels, cutover, ownership::execution};
    use axum::http::Method;

    let mut f = Fixture::new().await;
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    f.shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let channel = discord_mock::CHANNEL_ID;
    let provider = ProviderKind::Claude;
    let local = SELF_INSTANCE_ID
        .get()
        .map_or("notice-local", String::as_str);
    let _boot = cutover::test_override::force_boot(
        BootChannels::validate(&pg_owned_o_config(channel, local)).unwrap(),
    );
    execution::tests::admission(&pool, provider.as_str(), channel, "notice-remote").await;
    f.shared.settings.write().await.owner_user_id = Some(discord_mock::USER_ID);

    let now = chrono::Utc::now();
    let checkpoint = ((now.timestamp_millis() as u64 - 1_420_070_400_000) << 22) | 121;
    let answered = checkpoint + 2;
    // The execution owner commits a normal turn while it has the gateway and before a hold exists.
    let turn = InflightTurnState::new(
        provider.clone(),
        channel,
        None,
        discord_mock::USER_ID,
        answered,
        0,
        "answered during takeover".into(),
        None,
        None,
        None,
        None,
        0,
    );
    assert!(receipt_settle::record(Some(&pool), &turn, TerminalOutcome::Completed, now).await);

    // The preferred gateway returns with an older checkpoint and the execution owner still remote.
    owner_execution::prepare(&provider, Some(&pool)).await;
    let history = (checkpoint..=checkpoint + 51)
        .map(|id| {
            let bot = ![checkpoint, checkpoint + 1, answered, checkpoint + 51].contains(&id);
            let mut message = discord_mock::history_message_json(id, "restart gap", bot);
            message["timestamp"] = serde_json::json!(now.to_rfc3339());
            message
        })
        .collect();
    f.state.replace_history(history);
    runtime_store::save_last_message_id(provider.as_str(), channel, checkpoint);
    let checkpoint_path = runtime_store::last_message_root()
        .unwrap()
        .join(provider.as_str())
        .join(format!("{channel}.txt"));
    let warning = serenity::ReactionType::Unicode("❗".into()).as_data();
    let requests = |id| {
        f.state.reaction_requests(&format!(
            "/api/v10/channels/{channel}/messages/{id}/reactions/{warning}/@me"
        ))
    };

    catch_up::tenure_gate::boot_catch_up(&f.http, &f.shared, &provider).await;
    remote_o_hold::sweep(&f.http, &f.shared, &provider, now)
        .await
        .unwrap();
    assert!(requests(checkpoint + 1).is_empty());
    assert!(requests(checkpoint + 51).is_empty());

    let expired = now + chrono::Duration::minutes(3);
    for _ in 0..2 {
        catch_up::catch_up_missed_messages(&f.http, &f.shared, &provider).await;
        remote_o_hold::sweep(&f.http, &f.shared, &provider, expired)
            .await
            .unwrap();
    }
    assert_eq!(requests(checkpoint + 1), [Method::PUT]);
    assert_eq!(requests(checkpoint + 51), [Method::PUT]);
    assert!(
        !requests(answered).contains(&Method::PUT),
        "the original answered before handback received a warning"
    );
    assert!(requests(checkpoint).is_empty());
    assert_eq!(
        std::fs::read_to_string(checkpoint_path).unwrap(),
        checkpoint.to_string()
    );
    assert!(f.held_sources().is_empty());
    assert_eq!(f.notices(), 0);

    drop(f);
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn consent_unverified_hold_notices_once_per_source_and_cause_and_keeps_custody() {
    let f = Fixture::new().await;
    let _boot = session_hosts::force_for_test(Some("node"), &[(discord_mock::CHANNEL_ID, "node")])
        .with_mode(EndpointMode::UserDefault);
    let checkpoints = Arc::new(AtomicUsize::new(0));
    assert!(
        f.live(SOURCE, &checkpoints).await.is_some(),
        "unverified_hold_keeps_its_error_result_contract"
    );
    assert_eq!(
        (f.notices(), checkpoints.load(Ordering::SeqCst), f.queued()),
        (1, 0, vec![SOURCE]),
        "unverified_hold_notices_once_and_keeps_original_custody_contract"
    );
    let sent = f.last_notice();
    assert!(
        sent.contains("원 입력은 보존됨")
            && sent.contains("원인: not_observed")
            && sent.contains("hosted_row_unverified"),
        "unverified_hold_notice_names_this_request_cause_contract: {sent:?}"
    );

    let channel = ChannelId::new(discord_mock::CHANNEL_ID);
    let taken = f
        .shared
        .mailbox(channel)
        .take_next_soft(QueuePersistenceContext::new(
            &ProviderKind::Claude,
            &f.shared.token_hash,
            None,
        ))
        .await;
    let original = taken.intervention.as_ref().expect("held original head");
    let drained = intake::admit_queued_intake(
        &f.deps(),
        ProviderKind::Claude,
        channel,
        original,
        original.author_id,
        "owner".into(),
        false,
        false,
        "consent-notice-test",
        taken.dispatch_lease.clone(),
    )
    .await;
    assert!(matches!(drained, QueuedAdmissionDisposition::Deferred));
    assert_eq!(
        (f.notices(), f.queued()),
        (1, vec![SOURCE]),
        "queued_redrain_of_same_cause_sends_no_notice_and_keeps_custody_contract"
    );

    assert!(f.live(SOURCE, &checkpoints).await.is_some());
    assert_eq!(
        f.notices(),
        1,
        "unread_source_replay_with_same_cause_is_suppressed_contract"
    );
    f.interrupt_store('a');
    assert!(f.live(SOURCE, &checkpoints).await.is_some());
    assert_eq!(
        f.notices(),
        2,
        "changed_cause_for_same_source_notices_once_more_contract"
    );
    assert!(
        f.last_notice().contains("consent_store_unavailable"),
        "changed_cause_notice_names_the_new_code_contract"
    );
    assert_eq!(checkpoints.load(Ordering::SeqCst), 0);
    assert!(f.queued().contains(&SOURCE));
}

#[tokio::test(flavor = "current_thread")]
async fn consent_store_refusal_reaches_discord_as_a_stable_code_without_runtime_paths() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new().await;
    let _boot = session_hosts::force_for_test(Some("node"), &[(discord_mock::CHANNEL_ID, "node")])
        .with_mode(EndpointMode::UserDefault);
    let checkpoints = Arc::new(AtomicUsize::new(0));
    let (loose, interrupted) = (SOURCE + 1, SOURCE + 2);
    std::fs::create_dir_all(f.store_dir()).unwrap();
    std::fs::set_permissions(f.store_dir(), std::fs::Permissions::from_mode(0o755)).unwrap();
    for (source, case) in [(loose, "store_mode"), (interrupted, "pending_marker")] {
        if source == interrupted {
            f.interrupt_store('b');
        }
        let before = f.notices();
        let reply = f.live(source, &checkpoints).await.expect(case);
        assert_eq!(f.notices(), before + 1, "{case}: one notice");
        let notice = f.last_notice();
        assert!(
            notice.contains("원 입력은 보존됨") && notice.contains("consent_store_unavailable"),
            "{case}: stable code contract: {notice:?}"
        );
        f.assert_no_runtime_path(&notice);
        f.assert_no_runtime_path(&reply);
        assert!(f.held_sources().contains(&source), "{case}: custody kept");
    }
    // Another marker names another file; the same cause stays one notice for the same source.
    f.interrupt_store('c');
    assert!(f.live(interrupted, &checkpoints).await.is_some());
    assert_eq!(
        f.notices(),
        2,
        "path_free_semantic_suppresses_the_same_cause_contract"
    );
    assert_eq!(checkpoints.load(Ordering::SeqCst), 0);
}

/// Fails the first observation with `Identity`; the next one first records another request's
/// `Ambiguous` observation of the same socket, then fails.
struct OverwrittenPeer(AtomicUsize);
impl PeerSource for OverwrittenPeer {
    fn snapshot(
        &self,
    ) -> Result<crate::services::session_host::policy::peer::PeerSnapshot, Unverified> {
        if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(Unverified::Identity);
        }
        let other = Err(Unverified::Ambiguous);
        diagnostics::record(std::path::Path::new(SOCKET), &ProofCache::default(), &other);
        Err(Unverified::Peer)
    }
}

struct ScopedPeer(Option<Arc<dyn PeerSource>>);
impl Drop for ScopedPeer {
    fn drop(&mut self) {
        TEST_SOURCE.with(|source| *source.borrow_mut() = self.0.take());
    }
}

#[tokio::test(flavor = "current_thread")]
async fn consent_hold_notice_keeps_its_own_observation_after_another_request_records_pg() {
    let mut f = Fixture::new().await;
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    f.shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let _boot = session_hosts::force_for_test(Some("node"), &[(discord_mock::CHANNEL_ID, "node")])
        .with_mode(EndpointMode::UserDefault);
    let peer = Arc::new(OverwrittenPeer(AtomicUsize::new(0)));
    let source: Arc<dyn PeerSource> = peer.clone();
    let _peer = ScopedPeer(TEST_SOURCE.with(|slot| slot.replace(Some(source))));
    let checkpoints = Arc::new(AtomicUsize::new(0));
    let held = SOURCE + 3;
    assert!(f.live(held, &checkpoints).await.is_some());
    assert_eq!(
        peer.0.load(Ordering::SeqCst),
        2,
        "the other observation landed before this hold was reported"
    );
    assert_eq!(f.notices(), 1);
    let notice = f.last_notice();
    assert!(
        notice.contains("원인: next_restart_policy_unverified:Identity")
            && notice.contains("loaded executable identity")
            && notice.contains("consent_preview_unavailable")
            && !notice.contains("ambiguous"),
        "notice_keeps_this_request_observation_contract: {notice:?}"
    );
    assert_eq!(
        (checkpoints.load(Ordering::SeqCst), f.queued()),
        (0, vec![held]),
        "observed_hold_keeps_original_custody_contract"
    );
    drop(f);
    pool.close().await;
    db.drop().await;
}

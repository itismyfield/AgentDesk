//! #4453 regression coverage for phase-1 catch-up classification order.
//!
//! These tests use the production classifier and sweep seam. In particular,
//! the mixed-page tests pin the checkpoint at the contiguous settled frontier:
//! terminal skips advance it, while a recoverable message blocked by capacity
//! remains strictly beyond it for the retry.

use crate::services::session_host;
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use poise::serenity_prelude as serenity;

use super::api::{CatchUpFetchCursor, CatchUpFetchRequest};
#[path = "i7441_tests.rs"]
pub(in crate::services::discord) mod i7441_tests;
use super::{
    CatchUpClassification, CatchUpClassificationDecision, CatchUpDeps, CatchUpDiscordApi,
    CatchUpMessageView, ChannelId, MessageId, ProviderKind, RuntimeChannelBindingStatus,
    catch_up_intervention_text, catch_up_source_generation, classify_catch_up_message,
    classify_catch_up_message_with_utility_resolution, run_catch_up_sweep, too_old_is_actionable,
};
use crate::services::discord::health::UtilityBotUserIdResolution;
use crate::services::turn_orchestrator::{
    Intervention, InterventionMode, MAX_INTERVENTIONS_PER_CHANNEL,
};

const CURRENT_BOT_ID: u64 = 9_001;
const INFO_BOT_ID: u64 = 1_481_522_187_197_218_816;
const ANNOUNCE_BOT_ID: u64 = 1_481_522_187_197_218_817;
const NOTIFY_BOT_ID: u64 = 1_481_522_187_197_218_818;
const HUMAN_ID: u64 = 9_002;
const UNAUTHORIZED_HUMAN_ID: u64 = 9_003;
/// Owner distinct from every author sent here: satisfies the owner requirement
/// without authorizing any author through ownership.
const OWNER_ID: u64 = 9_006;

fn view(author_id: u64, author_is_bot: bool, age_secs: i64, text: &str) -> CatchUpMessageView {
    CatchUpMessageView {
        message_id: 1_504_813_049_431_724_053,
        author_id,
        author_is_bot,
        deferred_human_rejection: Default::default(),
        age_secs,
        trimmed_text: text.trim().to_string(),
    }
}

fn classify(view: &CatchUpMessageView) -> CatchUpClassification {
    classify_catch_up_message(view, &HashSet::new(), &HashSet::new(), 300, &[], None, None)
}

fn classify_with_resolutions(
    view: &CatchUpMessageView,
    announce_resolution: UtilityBotUserIdResolution,
    notify_resolution: UtilityBotUserIdResolution,
) -> CatchUpClassificationDecision {
    classify_with_resolutions_for_author(view, announce_resolution, notify_resolution, true)
}

/// #6042: the authorization bit is now a classifier input for both catch-up
/// phases, so the sender-ordering tests above keep their pre-#6042 meaning by
/// passing an authorized author; only the gate's own tests pass `false`.
fn classify_with_resolutions_for_author(
    view: &CatchUpMessageView,
    announce_resolution: UtilityBotUserIdResolution,
    notify_resolution: UtilityBotUserIdResolution,
    author_is_authorized: bool,
) -> CatchUpClassificationDecision {
    classify_catch_up_message_with_utility_resolution(
        view,
        &HashSet::new(),
        &HashSet::new(),
        300,
        &[],
        announce_resolution,
        notify_resolution,
        author_is_authorized,
    )
}

#[test]
fn false_flag_non_allowlist_announce_dispatch_is_not_cancel_preserved() {
    let message = view(
        ANNOUNCE_BOT_ID,
        false,
        60,
        "DISPATCH:1f3c2b1a-0000-4000-8000-000000000000",
    );
    assert_eq!(
        classify_with_resolutions(
            &message,
            UtilityBotUserIdResolution::Resolved(ANNOUNCE_BOT_ID),
            UtilityBotUserIdResolution::Unconfigured,
        ),
        CatchUpClassificationDecision::Determinate(CatchUpClassification::Recover),
    );

    let source = catch_up_source_generation(
        MessageId::new(message.message_id),
        42,
        message.author_id,
        message.author_is_bot,
        &[],
        UtilityBotUserIdResolution::Resolved(ANNOUNCE_BOT_ID),
    );
    assert!(
        !source.preserve_on_cancel,
        "resolved announce identity must override a false Discord bot flag without an allowlist fixture"
    );
    let mut mentioned = message;
    mentioned.deferred_human_rejection = super::classification::DeferredHumanRejection::Sender;
    assert_eq!(
        classify_with_resolutions(
            &mentioned,
            UtilityBotUserIdResolution::Unavailable,
            UtilityBotUserIdResolution::Unconfigured,
        ),
        CatchUpClassificationDecision::UtilityIdentityUnavailable,
    );
    assert_eq!(
        classify_with_resolutions(
            &mentioned,
            UtilityBotUserIdResolution::Resolved(ANNOUNCE_BOT_ID),
            UtilityBotUserIdResolution::Unconfigured,
        ),
        CatchUpClassificationDecision::Determinate(CatchUpClassification::Recover),
    );
}

#[test]
fn notify_identity_is_terminal_before_age_even_when_discord_bot_flag_is_false() {
    for (label, age_secs) in [("stale", 3_600), ("fresh", 60)] {
        let message = view(
            NOTIFY_BOT_ID,
            false,
            age_secs,
            "✅ Task completed: informational echo",
        );
        let outcome = classify_catch_up_message(
            &message,
            &HashSet::new(),
            &HashSet::new(),
            300,
            &[NOTIFY_BOT_ID],
            Some(NOTIFY_BOT_ID),
            Some(NOTIFY_BOT_ID),
        );
        assert_eq!(
            outcome,
            CatchUpClassification::NotAllowed,
            "{label} notify output must never become a recoverable turn or TooOld evidence"
        );
        assert!(
            !too_old_is_actionable(
                outcome,
                message.author_id,
                message.author_is_bot,
                &[NOTIFY_BOT_ID],
                Some(NOTIFY_BOT_ID),
                Some(NOTIFY_BOT_ID),
            ),
            "{label} notify output must not enter the human warning gate"
        );
    }

    for (label, author_id, allowed_bot_ids, announce_bot_id, text) in [
        (
            "announce",
            ANNOUNCE_BOT_ID,
            Vec::new(),
            Some(ANNOUNCE_BOT_ID),
            "PM triage: inspect the stalled workflow",
        ),
        (
            "allowed",
            INFO_BOT_ID,
            vec![INFO_BOT_ID],
            None,
            "DISPATCH:1f3c2b1a-0000-4000-8000-000000000000",
        ),
    ] {
        let stale = view(author_id, false, 3_600, text);
        let fresh = view(author_id, false, 60, text);
        assert_eq!(
            classify_catch_up_message(
                &stale,
                &HashSet::new(),
                &HashSet::new(),
                300,
                &allowed_bot_ids,
                announce_bot_id,
                Some(NOTIFY_BOT_ID),
            ),
            CatchUpClassification::TooOld,
            "false-flag {label} identity must retain stale eligible-trigger semantics"
        );
        assert_eq!(
            classify_catch_up_message(
                &fresh,
                &HashSet::new(),
                &HashSet::new(),
                300,
                &allowed_bot_ids,
                announce_bot_id,
                Some(NOTIFY_BOT_ID),
            ),
            CatchUpClassification::Recover,
            "false-flag {label} identity must retain fresh eligible-trigger semantics"
        );
    }
}

#[test]
fn catch_up_human_visible_marker_recovers_and_strips_but_bot_marker_is_rejected() {
    let visible_marker = "[origin=operational_alert]please resume my work";
    let human = view(HUMAN_ID, false, 60, visible_marker);
    let bot = view(ANNOUNCE_BOT_ID, true, 60, visible_marker);

    assert_eq!(
        classify_catch_up_message(
            &human,
            &HashSet::new(),
            &HashSet::new(),
            300,
            &[ANNOUNCE_BOT_ID],
            Some(ANNOUNCE_BOT_ID),
            Some(NOTIFY_BOT_ID),
        ),
        CatchUpClassification::Recover,
        "a human's visible provenance literal must not discard catch-up input"
    );
    assert_eq!(
        catch_up_intervention_text(visible_marker, false),
        "please resume my work",
        "catch-up must strip the visible provenance literal before enqueueing human text"
    );
    assert_eq!(
        catch_up_intervention_text(visible_marker, true),
        visible_marker,
        "bot text must retain its marker until the sender policy rejects it"
    );
    assert_eq!(
        classify_catch_up_message(
            &bot,
            &HashSet::new(),
            &HashSet::new(),
            300,
            &[ANNOUNCE_BOT_ID],
            Some(ANNOUNCE_BOT_ID),
            Some(NOTIFY_BOT_ID),
        ),
        CatchUpClassification::NotAllowed,
        "the same marker must continue to reject an announce-bot sender"
    );
}

#[test]
fn provider_background_subtext_never_recovers_or_becomes_actionable_too_old() {
    use CatchUpClassification::NotAllowed;

    for (text, age_secs) in [
        "-# ✅ Background command \"short task\" completed (exit code 0)",
        "-# ⌨️ first \\*\\*bold\\*\\*\n-# second\n-# third",
        "-# ⌨️ tui direct input\n```\nfirst **bold**\nsecond\nthird\n```",
    ]
    .into_iter()
    .flat_map(|text| [60, 3_600].map(|age_secs| (text, age_secs)))
    {
        for (author_id, author_is_bot, expected) in [
            (INFO_BOT_ID, true, NotAllowed),
            (INFO_BOT_ID, false, NotAllowed),
            (NOTIFY_BOT_ID, true, NotAllowed),
        ] {
            let message = view(author_id, author_is_bot, age_secs, text);
            let outcome = classify_catch_up_message(
                &message,
                &HashSet::new(),
                &HashSet::new(),
                300,
                &[INFO_BOT_ID],
                None,
                Some(NOTIFY_BOT_ID),
            );
            assert_eq!(outcome, expected, "age={age_secs}, author={author_id}");
        }
    }
}

type ScopedRuntimeRoot = crate::config::TestRuntimeRootGuard;

pub(super) fn scoped_runtime_root() -> ScopedRuntimeRoot {
    ScopedRuntimeRoot::with_isolated_config()
}

pub(super) fn message_id_with_age(sequence: u64, age: Duration) -> MessageId {
    const DISCORD_EPOCH_MS: i64 = 1_420_070_400_000;
    let age_ms = i64::try_from(age.as_millis()).expect("test age fits in i64 millis");
    let timestamp_ms = chrono::Utc::now().timestamp_millis() - age_ms;
    let discord_ms = u64::try_from(timestamp_ms - DISCORD_EPOCH_MS)
        .expect("test timestamp must be after Discord epoch");
    MessageId::new((discord_ms << 22) | sequence)
}

pub(super) fn discord_message(
    channel_id: ChannelId,
    message_id: MessageId,
    author_id: u64,
    author_is_bot: bool,
    text: &str,
) -> serenity::Message {
    let mut author = serenity::User::default();
    author.id = serenity::UserId::new(author_id);
    author.name = format!("user-{author_id}");
    author.bot = author_is_bot;

    let mut message = serenity::Message::default();
    message.id = message_id;
    message.channel_id = channel_id;
    message.author = author;
    message.content = text.to_string();
    message.timestamp = message_id.created_at();
    message
}

pub(super) fn write_checkpoint(
    root: &std::path::Path,
    provider: &ProviderKind,
    channel_id: ChannelId,
    checkpoint: u64,
) {
    let path = checkpoint_path(root, provider, channel_id);
    std::fs::create_dir_all(path.parent().expect("last-message provider dir"))
        .expect("create last-message provider dir");
    std::fs::write(path, checkpoint.to_string()).expect("write last-message checkpoint");
    let progress = serde_json::json!({
        "version": 1, "provider": provider.as_str(), "channel_id": channel_id.get(),
        "after": checkpoint, "origin": "observed_frontier",
    });
    std::fs::write(
        checkpoint_path(root, provider, channel_id).with_extension("sweep.json"),
        progress.to_string(),
    )
    .expect("seed scanner checkpoint");
}

fn checkpoint_path(
    root: &std::path::Path,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> std::path::PathBuf {
    root.join("runtime")
        .join("last_message")
        .join(provider.as_str())
        .join(format!("{}.txt", channel_id.get()))
}

fn write_role_map(root: &std::path::Path, provider: &ProviderKind, channel_id: ChannelId) {
    crate::services::discord::agentdesk_config::write_bindings_for_test(
        root,
        serde_json::json!([{"id": "adk-cc", "name": "Catch up", "provider": provider.as_str(),
            "channels": {provider.as_str(): {"id": channel_id.to_string(), "prompt_file": "prompt.md"}}}]),
    );
}

type ScriptedHistoryFetches = Mutex<VecDeque<Result<Vec<serenity::Message>, String>>>;

struct TestCatchUpApi {
    current_user_id: Option<u64>,
    messages: Vec<serenity::Message>,
    phase2_messages: Option<Vec<serenity::Message>>,
    scripted_fetches: Option<ScriptedHistoryFetches>,
    fetch_calls: AtomicUsize,
    dead_letters: Arc<Mutex<Vec<crate::db::relay_dead_letter::RelayDeadLetterRecord>>>,
    announce_resolution: UtilityBotUserIdResolution,
    notify_resolution: UtilityBotUserIdResolution,
    fail_dead_letter: bool,
}

impl TestCatchUpApi {
    fn new(messages: Vec<serenity::Message>) -> Self {
        Self {
            current_user_id: Some(CURRENT_BOT_ID),
            messages,
            phase2_messages: None,
            scripted_fetches: None,
            fetch_calls: AtomicUsize::new(0),
            dead_letters: Arc::new(Mutex::new(Vec::new())),
            announce_resolution: UtilityBotUserIdResolution::Unconfigured,
            notify_resolution: UtilityBotUserIdResolution::Unconfigured,
            fail_dead_letter: false,
        }
    }

    fn with_utility_bot_ids(
        mut self,
        announce_bot_id: Option<u64>,
        notify_bot_id: Option<u64>,
    ) -> Self {
        self.announce_resolution = announce_bot_id.map_or(
            UtilityBotUserIdResolution::Unconfigured,
            UtilityBotUserIdResolution::Resolved,
        );
        self.notify_resolution = notify_bot_id.map_or(
            UtilityBotUserIdResolution::Unconfigured,
            UtilityBotUserIdResolution::Resolved,
        );
        self
    }

    fn with_utility_bot_resolutions(
        mut self,
        announce_resolution: UtilityBotUserIdResolution,
        notify_resolution: UtilityBotUserIdResolution,
    ) -> Self {
        self.announce_resolution = announce_resolution;
        self.notify_resolution = notify_resolution;
        self
    }

    fn with_phase2_messages(mut self, messages: Vec<serenity::Message>) -> Self {
        self.phase2_messages = Some(messages);
        self
    }

    fn with_scripted_fetches(
        mut self,
        fetches: Vec<Result<Vec<serenity::Message>, String>>,
    ) -> Self {
        self.scripted_fetches = Some(Mutex::new(fetches.into()));
        self
    }
}

#[async_trait::async_trait]
impl CatchUpDiscordApi for TestCatchUpApi {
    async fn current_user_id(&self) -> Result<Option<u64>, String> {
        Ok(self.current_user_id)
    }

    async fn resolve_runtime_channel_binding_status(
        &self,
        _provider: &ProviderKind,
        _channel_id: ChannelId,
    ) -> RuntimeChannelBindingStatus {
        RuntimeChannelBindingStatus::Owned
    }

    async fn fetch_messages(
        &self,
        _channel_id: ChannelId,
        _request: CatchUpFetchRequest,
    ) -> Result<Vec<serenity::Message>, String> {
        let call = self.fetch_calls.fetch_add(1, Ordering::Relaxed);
        if let Some(fetches) = &self.scripted_fetches {
            return fetches
                .lock()
                .expect("scripted fetch lock")
                .pop_front()
                .expect("scripted fetch response");
        }
        Ok(if call > 0 {
            self.phase2_messages
                .as_ref()
                .unwrap_or(&self.messages)
                .clone()
        } else {
            self.messages.clone()
        })
    }

    async fn cleanup_recovered_catch_up_hourglass(
        &self,
        _shared: &Arc<super::SharedData>,
        _channel_id: ChannelId,
        _message_id: MessageId,
    ) {
    }

    async fn record_too_old_dead_letter(
        &self,
        pool: Option<&sqlx::PgPool>,
        record: crate::db::relay_dead_letter::RelayDeadLetterRecord,
    ) -> Option<crate::db::relay_dead_letter::TooOldRecordOutcome> {
        self.dead_letters
            .lock()
            .expect("dead-letter capture lock")
            .push(record.clone());
        if self.fail_dead_letter {
            return None;
        }
        if pool.is_some() {
            crate::db::relay_dead_letter::record_too_old(pool, record).await
        } else {
            Some(crate::db::relay_dead_letter::TooOldRecordOutcome::Inserted)
        }
    }

    async fn utility_bot_user_ids(
        &self,
        _shared: &super::SharedData,
    ) -> (UtilityBotUserIdResolution, UtilityBotUserIdResolution) {
        (self.announce_resolution, self.notify_resolution)
    }
}

#[tokio::test(flavor = "current_thread")]
async fn production_two_scan_retries_unavailable_announce_then_recovers() {
    let root = scoped_runtime_root();
    let shared = super::super::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(4_453_007);
    let announce_message_id = message_id_with_age(1, Duration::from_secs(30));
    let initial_checkpoint = announce_message_id.get() - 1;
    write_checkpoint(root.path(), &provider, channel_id, initial_checkpoint);
    shared.settings.write().await.allowed_bot_ids = vec![ANNOUNCE_BOT_ID];
    let message = discord_message(
        channel_id,
        announce_message_id,
        ANNOUNCE_BOT_ID,
        true,
        "PM triage: inspect the stalled workflow",
    );

    let first_api = TestCatchUpApi::new(vec![message.clone()]);
    let first_api = first_api.with_utility_bot_resolutions(
        UtilityBotUserIdResolution::Unavailable,
        UtilityBotUserIdResolution::Unconfigured,
    );
    run_catch_up_sweep(CatchUpDeps::new(&first_api, &shared, &provider)).await;

    assert!(
        shared
            .last_message_ids
            .get(&channel_id)
            .is_none_or(|checkpoint| *checkpoint < announce_message_id.get()),
        "an ambiguous markerless announce message must remain beyond the durable frontier"
    );
    let first_retry = shared
        .catch_up_retry_pending
        .get(&channel_id)
        .expect("identity uncertainty must preserve a bounded retry");
    assert_eq!(first_retry.checkpoint, initial_checkpoint);
    drop(first_retry);
    assert!(
        super::super::mailbox_snapshot(&shared, channel_id)
            .await
            .intervention_queue
            .is_empty(),
        "the unavailable scan must neither lose nor prematurely enqueue the message"
    );

    let pending_retry_channels = HashSet::from([channel_id]);
    let second_api = TestCatchUpApi::new(vec![message]);
    let second_api = second_api.with_utility_bot_resolutions(
        UtilityBotUserIdResolution::Resolved(ANNOUNCE_BOT_ID),
        UtilityBotUserIdResolution::Unconfigured,
    );
    run_catch_up_sweep(
        CatchUpDeps::new(&second_api, &shared, &provider)
            .with_pending_retry_channels(&pending_retry_channels),
    )
    .await;

    let mailbox = super::super::mailbox_snapshot(&shared, channel_id).await;
    assert_eq!(
        mailbox
            .intervention_queue
            .iter()
            .map(|intervention| intervention.message_id)
            .collect::<Vec<_>>(),
        vec![announce_message_id],
        "the resolved scan must recover the exact markerless announce trigger"
    );
    assert!(!mailbox.intervention_queue[0].preserve_on_cancel());
    assert_eq!(
        shared.last_message_ids.get(&channel_id).map(|id| *id),
        Some(announce_message_id.get())
    );
    assert!(!shared.catch_up_retry_pending.contains_key(&channel_id));
}

#[tokio::test(flavor = "current_thread")]
async fn recent_partial_page_failure_preserves_gap_then_recovers_older_human() {
    let root = scoped_runtime_root();
    let shared = super::super::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(4_453_010);
    write_role_map(root.path(), &provider, channel_id);
    // #6042: phase 1 now gates on `author_is_authorized`, and
    // `user_is_authorized` is false for every id under default test settings.
    // Without this the fresh human message classifies `NotAllowed` and the
    // sweep never reaches the behaviour this test exists to pin.
    {
        let mut settings = shared.settings.write().await;
        settings.owner_user_id = Some(OWNER_ID);
        settings.allow_all_users = true;
    }

    let newest_terminal_id = message_id_with_age(3, Duration::from_secs(30));
    let buried_human_id = message_id_with_age(2, Duration::from_secs(120));
    let age_boundary_bot_id = message_id_with_age(1, Duration::from_secs(360));
    let newest_terminal = discord_message(
        channel_id,
        newest_terminal_id,
        INFO_BOT_ID,
        true,
        "informational terminal-only page",
    );
    let buried_human = discord_message(
        channel_id,
        buried_human_id,
        HUMAN_ID,
        false,
        "page 2 user request",
    );
    let age_boundary_bot = discord_message(
        channel_id,
        age_boundary_bot_id,
        INFO_BOT_ID,
        true,
        "older non-actionable boundary",
    );

    let first_api = TestCatchUpApi::new(Vec::new());
    let first_api = first_api.with_scripted_fetches(vec![
        Ok(vec![newest_terminal.clone()]),
        Err("transient page 2 failure".to_string()),
        Ok(Vec::new()), // mutation-only phase-2 fallback; normally left unused
    ]);
    run_catch_up_sweep(CatchUpDeps::new(&first_api, &shared, &provider)).await;

    assert!(
        shared.last_message_ids.get(&channel_id).is_none(),
        "a newer terminal-only partial page must not create a durable frontier past the unknown gap"
    );
    assert!(
        super::super::mailbox_snapshot(&shared, channel_id)
            .await
            .intervention_queue
            .is_empty(),
        "an incomplete Recent batch is retried as a whole rather than partially committed"
    );
    assert!(
        first_api
            .dead_letters
            .lock()
            .expect("dead-letter capture lock")
            .is_empty()
    );
    assert_eq!(
        first_api.fetch_calls.load(Ordering::Relaxed),
        2,
        "phase 2 must not bypass an incomplete Recent lower gap"
    );

    let second_api = TestCatchUpApi::new(Vec::new());
    let second_api = second_api.with_scripted_fetches(vec![
        Ok(vec![newest_terminal]),
        Ok(vec![buried_human, age_boundary_bot]),
        Ok(Vec::new()), // phase-2 backstop
    ]);
    run_catch_up_sweep(CatchUpDeps::new(&second_api, &shared, &provider)).await;

    let mailbox = super::super::mailbox_snapshot(&shared, channel_id).await;
    assert_eq!(
        mailbox
            .intervention_queue
            .iter()
            .map(|intervention| intervention.message_id)
            .collect::<Vec<_>>(),
        vec![buried_human_id],
        "the next complete Recent scan must recover the human hidden behind the failed page"
    );
    assert!(mailbox.intervention_queue[0].preserve_on_cancel());
    assert_eq!(
        shared.last_message_ids.get(&channel_id).map(|id| *id),
        Some(newest_terminal_id.get()),
        "only the complete oldest-first batch may advance the settled frontier"
    );
}

#[path = "too_old_drop_pg_tests.rs"]
mod too_old_drop_pg_tests;

async fn queued_sources(
    shared: &crate::services::discord::SharedData,
    channel_id: ChannelId,
) -> Vec<MessageId> {
    crate::services::discord::mailbox_snapshot(shared, channel_id)
        .await
        .intervention_queue
        .iter()
        .flat_map(|intervention| intervention.source_message_ids.clone())
        .collect()
}

fn queued_intervention(message_id: MessageId, index: usize) -> Intervention {
    Intervention {
        author_id: serenity::UserId::new(HUMAN_ID),
        author_is_bot: false,
        message_id,
        queued_generation: super::runtime_store::process_generation(),
        source_message_ids: vec![message_id],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: format!("already queued {index}"),
        mode: InterventionMode::Soft,
        created_at: Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

/// #5996 / contract I20: phase 2 finds this message only in
/// `intervention_queue`. That membership says the message was accepted for a
/// turn, never that a turn took it, so the skip is right and the checkpoint
/// advance is not: the advance rides `phase2_retry_after_checkpoint` into the
/// retry state and the retry scan then fetches only past it, so a queue entry
/// that is dropped before it drains is never seen again.
#[tokio::test(flavor = "current_thread")]
async fn queue_membership_alone_does_not_advance_the_phase2_checkpoint() {
    let root = scoped_runtime_root();
    let shared = super::super::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(4_453_016);
    // Both catch-up phases pass `author_is_authorized` into
    // `classify_catch_up_message_with_utility_resolution` — #6042 merged the
    // phase-2 gate into that shared path — and `user_is_authorized` is false
    // for every id under default test settings. Without this the fresh human
    // message classifies `NotAllowed`, phase 2 skips it before the capacity
    // gate, and the sweep never reaches the checkpoint decision this test
    // exists to pin.
    {
        let mut settings = shared.settings.write().await;
        settings.owner_user_id = Some(OWNER_ID);
        settings.allow_all_users = true;
    }

    let bot_id = message_id_with_age(1, Duration::from_secs(300));
    let queued_id = message_id_with_age(2, Duration::from_secs(120));
    let fresh_id = message_id_with_age(3, Duration::from_secs(30));
    // Registers the channel and puts phase 1 in `After(..)` mode, so phase 1
    // takes fetch call 0 (the empty list) and phase 2 takes call 1. Phase 2's
    // own starting checkpoint comes from the in-memory `last_message_ids`,
    // which an empty phase-1 page leaves untouched.
    write_checkpoint(root.path(), &provider, channel_id, bot_id.get());

    // Fill to capacity with `queued_id` among the entries: phase 2 then skips
    // it as a duplicate and defers on `fresh_id`, and that defer is what
    // publishes the phase-2 checkpoint where this test can read it.
    for index in 0..MAX_INTERVENTIONS_PER_CHANNEL {
        let id = if index == 0 {
            queued_id
        } else {
            MessageId::new(8_100_000_000_000_000_000 + index as u64)
        };
        let outcome = super::super::mailbox_enqueue_intervention(
            &shared,
            &provider,
            channel_id,
            queued_intervention(id, index),
        )
        .await;
        assert!(super::catch_up_enqueue_accepted(&outcome));
    }

    let api = TestCatchUpApi::new(Vec::new());
    let api = api.with_phase2_messages(vec![
        discord_message(
            channel_id,
            fresh_id,
            HUMAN_ID,
            false,
            "newer unanswered request",
        ),
        discord_message(
            channel_id,
            queued_id,
            HUMAN_ID,
            false,
            "queued but never dispatched",
        ),
        discord_message(
            channel_id,
            bot_id,
            CURRENT_BOT_ID,
            true,
            "previous bot response",
        ),
    ]);
    run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &provider)).await;

    // This proves phase 2 issued its own request. It does NOT prove the sweep
    // reached the message loop: the empty-page bail and the "no bot response
    // found" bail both run after this counter moves. The retry assertion below
    // is what pins that the loop ran and stopped where it should.
    assert!(
        api.fetch_calls.load(Ordering::Relaxed) >= 2,
        "phase 2 must have run its own fetch"
    );
    let retry = shared
        .catch_up_retry_pending
        .get(&channel_id)
        .expect("the capacity-blocked fresh message must stay recoverable");
    assert_eq!(
        retry.checkpoint,
        bot_id.get(),
        "queue membership is not evidence of dispatch and must not move the checkpoint"
    );
    assert!(
        retry.checkpoint < queued_id.get(),
        "a checkpoint at or past the queued message forecloses its recovery"
    );
    assert!(
        shared.last_message_ids.get(&channel_id).is_none(),
        "a scan that recovered nothing must not establish a durable frontier"
    );
}

// ---------------------------------------------------------------------------
// #4564 durable completed-turn ledger: an already-answered inbound message must
// never be re-flagged "restart-gap TooOld", while a genuinely-undelivered one
// still ages out (no silent loss). The Settled branch is a NEW guard, so each
// test below fails by ASSERT (not a compile error) under the named mutation.
// ---------------------------------------------------------------------------

/// Test 2: an aged inbound message WITH a confirmed terminal delivery on the
/// ledger classifies `Settled`, pre-empting the age gate.
///
/// MUTATION: deleting the `settled_ids.contains(..)` branch in
/// `classify_catch_up_message` makes this return `TooOld` — caught here by the
/// assert, since the `Settled` variant still exists (used by stats + tests) so
/// removing the branch is not a compile error.
#[test]
fn aged_message_on_the_ledger_is_settled_not_too_old() {
    let message = view(HUMAN_ID, false, 3600, "아까 그거 다 됐어?");
    let mut settled = HashSet::new();
    settled.insert(message.message_id);
    assert_eq!(
        classify_catch_up_message(&message, &HashSet::new(), &settled, 300, &[], None, None),
        CatchUpClassification::Settled,
        "an aged message on the completed-turn ledger must be Settled, not TooOld"
    );
}

/// Test 5 (P1 silent-loss guard — why #4600 was closed): a `DeliveredCommit`
/// written to the delivery-record frontier must NOT be treated as "settled".
/// ONLY a completed-turn LEDGER append settles. This simulates a crash after the
/// frontier write but before the ledger append: the consult set stays empty and
/// the row still ages to TooOld/DLQ (no false suppression, no silent loss).
// .generation marker 는 Unix 전용 tmux wrapper 만 쓰고 non-unix 의 generation 은 0(불신)이라 generation 에 묶인 durable frontier 경로가 Windows 에는 없다.
#[cfg(unix)]
#[test]
fn delivery_frontier_without_ledger_append_is_not_settled() {
    let _root = scoped_runtime_root();
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(4_564_005);
    let message = view(HUMAN_ID, false, 3600, "크래시 직전에 배달된 답변");
    let tmux_session_name = "AgentDesk-claude-ledger-frontier-only";
    let generation_path = session_host::session_temp_path(tmux_session_name, "generation");
    std::fs::create_dir_all(std::path::Path::new(&generation_path).parent().unwrap()).unwrap();
    std::fs::write(&generation_path, "test-generation").unwrap();
    let generation_mtime_ns =
        crate::services::discord::outbound::delivery_record::current_generation_mtime_ns(
            tmux_session_name,
        );

    // The delivery committed (frontier written)...
    crate::services::discord::outbound::delivery_record::write_delivered_frontier(
        &provider,
        channel_id.get(),
        tmux_session_name,
        crate::services::discord::outbound::delivery_record::DeliveredCommit {
            range: (0, 128),
            generation_mtime_ns,
            attempts: 1,
            panel_msg_id: Some(message.message_id),
            panel_channel_id: Some(channel_id.get()),
        },
    )
    .expect("write delivery frontier");

    // ...but the ledger was never appended, so the consult set is empty.
    let settled = crate::services::discord::outbound::completed_turn_ledger::settled_user_msg_ids(
        &provider,
        channel_id.get(),
    );
    assert!(
        !settled.contains(&message.message_id),
        "a delivery frontier must never leak into the settled set (#4600 P1)"
    );
    assert_eq!(
        classify_catch_up_message(&message, &HashSet::new(), &settled, 300, &[], None, None),
        CatchUpClassification::TooOld,
        "ledger absence must fall through to TooOld/DLQ (no silent loss)"
    );
}

// ---------------------------------------------------------------------------
// #6042: catch-up phase 1 had no author authorization gate. Phase 2 already
// refused unauthorized authors, so a message that arrived while the relay was
// down could start a turn that the same message could never have started while
// the relay was up. These tests pin the gate BEHAVIOURALLY — queue membership
// and checkpoint motion — rather than on the classifier's return value, so
// cutting the wiring at the phase-1 call site cannot leave them green.
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "current_thread")]
async fn phase1_unauthorized_human_is_not_enqueued() {
    let root = scoped_runtime_root();
    let shared = super::super::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(4_604_201);
    let human_message_id = message_id_with_age(1, Duration::from_secs(30));
    write_checkpoint(
        root.path(),
        &provider,
        channel_id,
        human_message_id.get() - 1,
    );

    // Default test settings authorize nobody: `allow_all_users` is false,
    // `owner_user_id` is None, `allowed_user_ids` is empty.
    let api = TestCatchUpApi::new(vec![discord_message(
        channel_id,
        human_message_id,
        HUMAN_ID,
        false,
        "미인가 사용자의 복구 요청",
    )]);
    let api = api.with_utility_bot_ids(Some(ANNOUNCE_BOT_ID), Some(NOTIFY_BOT_ID));

    run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &provider)).await;

    let mailbox = super::super::mailbox_snapshot(&shared, channel_id).await;
    assert!(
        !mailbox
            .intervention_queue
            .iter()
            .any(|intervention| intervention.message_id == human_message_id),
        "an unauthorized author's message must not become recovery work in phase 1"
    );
    assert!(
        mailbox.intervention_queue.is_empty(),
        "the refused message is the only message in the scan"
    );
    // The refusal is terminal, not a deferral: the settled frontier must move
    // past the message so the next sweep does not rescan it forever.
    assert_eq!(
        shared.last_message_ids.get(&channel_id).map(|id| *id),
        Some(human_message_id.get()),
        "a terminally refused message must retire on the durable frontier"
    );
    assert!(
        !shared.catch_up_retry_pending.contains_key(&channel_id),
        "authorization refusal is not an ambiguity and must not arm a retry"
    );
}

/// #6042 left phase 2 unchanged in behaviour, but the repo pinned that
/// behaviour nowhere: before this test, replacing the phase-2 call site's
/// authorization argument with `true` broke nothing.
#[tokio::test(flavor = "current_thread")]
async fn phase2_unauthorized_human_is_not_enqueued() {
    let root = scoped_runtime_root();
    let shared = super::super::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(4_604_204);
    let bot_id = message_id_with_age(1, Duration::from_secs(300));
    let fresh_id = message_id_with_age(2, Duration::from_secs(30));
    // Registers the channel and puts phase 1 in `After(..)` mode, so phase 1
    // takes fetch call 0 (the empty list) and phase 2 takes call 1.
    write_checkpoint(root.path(), &provider, channel_id, bot_id.get());

    let api = TestCatchUpApi::new(Vec::new());
    let api = api.with_phase2_messages(vec![
        discord_message(
            channel_id,
            fresh_id,
            HUMAN_ID,
            false,
            "미인가 사용자의 phase 2 요청",
        ),
        discord_message(
            channel_id,
            bot_id,
            CURRENT_BOT_ID,
            true,
            "previous bot response",
        ),
    ]);

    run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &provider)).await;

    assert!(
        api.fetch_calls.load(Ordering::Relaxed) >= 2,
        "phase 2 must have run its own fetch"
    );
    let mailbox = super::super::mailbox_snapshot(&shared, channel_id).await;
    assert!(
        mailbox.intervention_queue.is_empty(),
        "phase 2 must keep refusing an unauthorized author"
    );
}

async fn assert_catch_up_human_mentions_are_skipped(phase2: bool) {
    let root = scoped_runtime_root();
    let shared = super::super::make_shared_data_for_tests();
    {
        let mut settings = shared.settings.write().await;
        settings.owner_user_id = Some(HUMAN_ID);
        settings.allowed_bot_ids.push(INFO_BOT_ID);
    }
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(8_776_001 + u64::from(phase2));
    let bot_anchor = message_id_with_age(1, Duration::from_secs(720));
    let aged_id = message_id_with_age(1, Duration::from_secs(660));
    let mention_id = message_id_with_age(1, Duration::from_secs(30));
    let plain_id = MessageId::new(mention_id.get() + 1);
    let bot_mention_id = MessageId::new(mention_id.get() + 2);
    let allowed_mention_id = MessageId::new(mention_id.get() + 3);
    let notify_mention_id = if phase2 {
        message_id_with_age(1, Duration::from_secs(420))
    } else {
        MessageId::new(mention_id.get() + 4)
    };
    let announce_id = MessageId::new(mention_id.get() + 5);
    let allowed_id = MessageId::new(mention_id.get() + 6);
    write_checkpoint(root.path(), &provider, channel, bot_anchor.get());

    let mut human = serenity::User::default();
    human.id = serenity::UserId::new(UNAUTHORIZED_HUMAN_ID);
    let mut aged = discord_message(channel, aged_id, HUMAN_ID, false, "<@9003> old chat");
    aged.mentions.push(human.clone());
    let mut mention = discord_message(channel, mention_id, HUMAN_ID, false, "<@9003> human chat");
    mention.mentions.push(human.clone());
    let plain = discord_message(channel, plain_id, HUMAN_ID, false, "run the normal request");
    let targets = [
        (ANNOUNCE_BOT_ID, bot_mention_id),
        (INFO_BOT_ID, allowed_mention_id),
    ];
    let reply = |(author, id): (u64, MessageId)| {
        let mut bot = serenity::User::default();
        bot.id = serenity::UserId::new(author);
        let mut message = discord_message(
            channel,
            id,
            HUMAN_ID,
            false,
            &format!("<@{author}> run this"),
        );
        message.kind = serenity::model::channel::MessageType::InlineReply;
        message.mentions.push(bot);
        message
    };
    let notify_reply = reply((NOTIFY_BOT_ID, notify_mention_id));
    let anchor = || {
        discord_message(
            channel,
            bot_anchor,
            CURRENT_BOT_ID,
            true,
            "previous bot response",
        )
    };
    let unavailable = if phase2 {
        TestCatchUpApi::new(Vec::new()).with_scripted_fetches(vec![
            Err("phase 1 fetch unavailable".into()),
            Ok(vec![notify_reply.clone(), anchor()]),
        ])
    } else {
        TestCatchUpApi::new(vec![notify_reply.clone()])
    }
    .with_utility_bot_resolutions(
        UtilityBotUserIdResolution::Resolved(ANNOUNCE_BOT_ID),
        UtilityBotUserIdResolution::Unavailable,
    );
    run_catch_up_sweep(CatchUpDeps::new(&unavailable, &shared, &provider)).await;
    assert!(
        super::super::mailbox_snapshot(&shared, channel)
            .await
            .intervention_queue
            .is_empty()
    );
    assert!(unavailable.dead_letters.lock().unwrap().is_empty());
    assert!(
        shared
            .last_message_ids
            .get(&channel)
            .is_none_or(|id| *id < notify_mention_id.get())
    );
    assert!(shared.catch_up_retry_pending.contains_key(&channel));

    let mut announce = discord_message(
        channel,
        announce_id,
        ANNOUNCE_BOT_ID,
        false,
        "<@9003> inspect the handoff",
    );
    let mut allowed = discord_message(
        channel,
        allowed_id,
        INFO_BOT_ID,
        false,
        "DISPATCH:1f3c2b1a-0000-4000-8000-000000000000 <@9003>",
    );
    for message in [&mut announce, &mut allowed] {
        message.kind = serenity::model::channel::MessageType::InlineReply;
        message.mentions.push(human.clone());
    }
    let mut messages = vec![allowed, announce];
    if !phase2 {
        messages.push(notify_reply.clone());
    }
    messages.extend(targets.into_iter().rev().map(reply));
    messages.extend([plain, mention, aged]);
    let api = if phase2 {
        messages.push(anchor());
        TestCatchUpApi::new(vec![notify_reply]).with_phase2_messages(messages)
    } else {
        TestCatchUpApi::new(messages)
    }
    .with_utility_bot_ids(Some(ANNOUNCE_BOT_ID), Some(NOTIFY_BOT_ID));

    let retry_channels = HashSet::from([channel]);
    run_catch_up_sweep(
        CatchUpDeps::new(&api, &shared, &provider).with_pending_retry_channels(&retry_channels),
    )
    .await;

    let mailbox = super::super::mailbox_snapshot(&shared, channel).await;
    let queued: Vec<_> = mailbox
        .intervention_queue
        .iter()
        .flat_map(|item| item.source_message_ids.iter().copied())
        .collect();
    let mut expected = [
        plain_id,
        bot_mention_id,
        allowed_mention_id,
        notify_mention_id,
        announce_id,
        allowed_id,
    ];
    expected.sort_unstable();
    assert_eq!(queued, expected, "phase2={phase2}");
    assert!(api.dead_letters.lock().unwrap().is_empty());
    assert_eq!(
        shared.last_message_ids.get(&channel).map(|id| *id),
        Some(allowed_id.get())
    );
    assert!(!shared.catch_up_retry_pending.contains_key(&channel));
}

#[tokio::test(flavor = "current_thread")]
async fn catch_up_human_mentions_phase1() {
    assert_catch_up_human_mentions_are_skipped(false).await;
}

#[tokio::test(flavor = "current_thread")]
async fn catch_up_human_mentions_phase2() {
    assert_catch_up_human_mentions_are_skipped(true).await;
}

// Without an owner, catch-up refuses allow-all and allow-listed humans like live
// intake; each refusal is paired with an owner-only control on fresh state.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum OwnerlessGrant {
    AllowAll,
    Listed,
}

async fn grant_human(shared: &super::SharedData, grant: OwnerlessGrant, owner: Option<u64>) {
    let mut settings = shared.settings.write().await;
    settings.owner_user_id = owner;
    match grant {
        OwnerlessGrant::AllowAll => settings.allow_all_users = true,
        OwnerlessGrant::Listed => settings.allowed_user_ids = vec![HUMAN_ID],
    }
}

struct OwnerGateSweep {
    human_message_id: MessageId,
    queued: Vec<MessageId>,
    last_message_id: Option<u64>,
    retry_pending: bool,
}

async fn phase1_owner_gate_sweep(
    channel_id: ChannelId,
    grant: OwnerlessGrant,
    owner: Option<u64>,
) -> OwnerGateSweep {
    let root = scoped_runtime_root();
    let shared = super::super::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let human_message_id = message_id_with_age(1, Duration::from_secs(30));
    write_checkpoint(
        root.path(),
        &provider,
        channel_id,
        human_message_id.get() - 1,
    );
    grant_human(&shared, grant, owner).await;

    let api = TestCatchUpApi::new(vec![discord_message(
        channel_id,
        human_message_id,
        HUMAN_ID,
        false,
        "owner 미설정 구성의 복구 요청",
    )]);
    let api = api.with_utility_bot_ids(Some(ANNOUNCE_BOT_ID), Some(NOTIFY_BOT_ID));
    run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &provider)).await;

    let mailbox = super::super::mailbox_snapshot(&shared, channel_id).await;
    OwnerGateSweep {
        human_message_id,
        queued: mailbox
            .intervention_queue
            .iter()
            .map(|intervention| intervention.message_id)
            .collect(),
        last_message_id: shared.last_message_ids.get(&channel_id).map(|id| *id),
        retry_pending: shared.catch_up_retry_pending.contains_key(&channel_id),
    }
}

async fn assert_phase1_owner_gate(grant: OwnerlessGrant, channel_id: u64) {
    let refused = phase1_owner_gate_sweep(ChannelId::new(channel_id), grant, None).await;
    assert!(
        refused.queued.is_empty(),
        "{grant:?} without an owner must not become phase-1 recovery work, got {:?}",
        refused.queued
    );
    // Same terminal refusal contract as `phase1_unauthorized_human_is_not_enqueued`.
    assert_eq!(
        refused.last_message_id,
        Some(refused.human_message_id.get()),
        "{grant:?}: a terminally refused message must retire on the settled frontier"
    );
    assert!(
        !refused.retry_pending,
        "{grant:?}: authorization refusal must not arm a retry"
    );

    let control =
        phase1_owner_gate_sweep(ChannelId::new(channel_id + 1), grant, Some(OWNER_ID)).await;
    assert_eq!(
        control.queued,
        vec![control.human_message_id],
        "{grant:?} with only the owner added must recover the same message in phase 1"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn phase1_ownerless_allow_all_human_is_not_enqueued() {
    assert_phase1_owner_gate(OwnerlessGrant::AllowAll, 4_605_901).await;
    assert_phase1_owner_gate(OwnerlessGrant::Listed, 4_605_903).await;
}

// Unauthorized aged humans must not leave a DLQ record.

#[tokio::test(flavor = "current_thread")]
async fn phase1_unauthorized_human_too_old_is_not_dead_lettered() {
    let root = scoped_runtime_root();
    let shared = super::super::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(4_604_205);
    let aged_id = message_id_with_age(1, Duration::from_secs(3_600));
    write_checkpoint(root.path(), &provider, channel_id, aged_id.get() - 1);

    // Default settings authorize nobody.
    let api = TestCatchUpApi::new(vec![discord_message(
        channel_id,
        aged_id,
        UNAUTHORIZED_HUMAN_ID,
        false,
        "미인가 사용자의 오래된 요청",
    )]);
    let api = api.with_utility_bot_ids(Some(ANNOUNCE_BOT_ID), Some(NOTIFY_BOT_ID));

    run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &provider)).await;

    assert!(
        api.dead_letters
            .lock()
            .expect("dead-letter capture lock")
            .is_empty(),
        "an unauthorized author's content must not be persisted to the DLQ"
    );
    assert_eq!(
        shared.last_message_ids.get(&channel_id).map(|id| *id),
        Some(aged_id.get()),
        "the refusal is terminal and still retires on the durable frontier"
    );
    assert!(!shared.catch_up_retry_pending.contains_key(&channel_id));
    assert!(
        super::super::mailbox_snapshot(&shared, channel_id)
            .await
            .intervention_queue
            .is_empty()
    );
}

#[path = "frontier_sweep_tests.rs"]
mod frontier_sweep_tests;

#[path = "handled_command_tests.rs"]
mod handled_command_tests;

#[path = "injected_catch_up_tests.rs"]
pub(in crate::services::discord) mod injected_catch_up_tests;

#[path = "slash_message_tests.rs"]
mod slash_message_tests;

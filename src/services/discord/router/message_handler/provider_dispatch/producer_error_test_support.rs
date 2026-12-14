//! The bridge tests' handle on intake's own conversion of a provider `Err` into the turn's frame.

use super::{StreamingTurn, TurnHost};
use crate::services::agent_protocol::StreamMessage;
use crate::services::provider::{CancelToken, ProviderKind};
use std::sync::Arc;

/// The frame intake sends the bridge for an executor `Err` outside a managed submission.
pub(in crate::services::discord) fn producer_error_frame(
    channel_id: u64,
    error: String,
) -> Option<StreamMessage> {
    super::producer_error(None, channel_id, error)
}

pub(super) fn streaming_fixture<'a>(
    provider: &'a ProviderKind,
    host: &'a TurnHost,
    channel_id: u64,
    prompt: &'a str,
    cancel: Arc<CancelToken>,
) -> StreamingTurn<'a> {
    StreamingTurn {
        pool: None,
        registration_origin: None,
        agy_foreground: None,
        shared: None,
        provider,
        prompt,
        session_id: None,
        working_dir: "/tmp",
        system_prompt: None,
        allowed_tools: &[],
        cancel,
        codex_observation: None,
        tmux_session_name: None,
        teardown: None,
        host,
        channel_id,
        model: None,
        native_fast_mode: None,
        effort: None,
        codex_goals: None,
        compact_percent: None,
        compact_lower_bound_tokens: 0,
        compact_token_limit: None,
        dispatch_type: None,
        force_fresh: false,
        submission: None,
    }
}

#[cfg(unix)]
use std::path::Path;
#[cfg(unix)]
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};
#[cfg(unix)]
use std::time::{Duration, Instant};

#[cfg(unix)]
use serde_json::Value;
#[cfg(unix)]
use sqlx::PgPool;

#[cfg(unix)]
use crate::db::dispatched_sessions::hosted_execution::HostedRecord;
#[cfg(unix)]
use crate::services::discord::{SharedData, inflight};
#[cfg(unix)]
use crate::services::tui_o::exact_episode::{EpisodeEvidence, EpisodeMetadata, ExactEpisodePin};
#[cfg(unix)]
use poise::serenity_prelude::ChannelId;

#[cfg(unix)]
const PROVIDER_LIMIT: Duration = Duration::from_secs(30);

#[cfg(unix)]
pub(super) fn fixture_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

#[cfg(unix)]
pub(super) async fn load_hosted_record(pool: &PgPool, channel: u64) -> HostedRecord {
    let raw: Option<Value> =
        sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE channel_id = $1")
            .bind(channel.to_string())
            .fetch_one(pool)
            .await
            .unwrap();
    HostedRecord::decode(raw.as_ref())
}

#[cfg(unix)]
pub(super) fn fixture_pin(
    rt: &tokio::runtime::Runtime,
    pool: &PgPool,
    strict: bool,
    owner: &str,
) -> Option<ExactEpisodePin> {
    if !strict && !owner.contains("strict-") {
        return None;
    }
    let EpisodeEvidence::Pin(mut pin) = crate::services::tui_o::exact_episode::tests::fixture()
        .remove(0)
        .evidence
    else {
        panic!("pin fixture");
    };
    pin.episode = uuid::Uuid::new_v4();
    pin.owner = owner.to_owned();
    pin.source = None;
    let evidence = EpisodeMetadata::new(
        pin.episode,
        uuid::Uuid::new_v4(),
        EpisodeEvidence::Pin(pin.clone()),
    );
    rt.block_on(crate::services::tui_o::exact_pg::record_episode_evidence(
        true, pool, &evidence,
    ))
    .unwrap();
    Some(pin)
}

#[cfg(unix)]
pub(super) fn record_fixture_attempt(
    rt: &tokio::runtime::Runtime,
    pool: &PgPool,
    pin: &ExactEpisodePin,
    attempts: &Mutex<Vec<i64>>,
) {
    use crate::services::tui_o::{exact_episode::Authority, exact_pg};
    rt.block_on(async {
    let mut connection = pool.acquire().await.unwrap();
    let resolution = exact_pg::resolve_in_tx(&mut connection, pin.episode).await.unwrap();
    let attempted: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.delivery_journal_events WHERE canonical_payload->>'episode'=$1 AND canonical_payload->'evidence'->>'type'='InputAttemptBegun'",
    ).bind(pin.episode.to_string()).fetch_one(&mut *connection).await.unwrap();
    attempts.lock().unwrap().push(attempted);
    let expected = if attempted == 0 { Authority::Policy } else { Authority::Pending };
    assert_eq!(resolution.authority(), expected);
});
}

#[cfg(unix)]
pub(super) fn finish_provider(
    finished: &AtomicBool,
    cancel: &CancelToken,
    play: impl FnOnce(),
    join: impl FnOnce() -> (Result<(), String>, Vec<StreamMessage>),
) -> (Result<(), String>, Vec<StreamMessage>) {
    let played = std::panic::catch_unwind(std::panic::AssertUnwindSafe(play));
    let deadline = Instant::now() + PROVIDER_LIMIT;
    while played.is_ok() && !finished.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let outlived = played.is_ok() && !finished.load(Ordering::SeqCst);
    if played.is_err() || outlived {
        cancel.cancelled.store(true, Ordering::SeqCst);
    }
    let (result, messages) = join();
    if let Err(panic) = played {
        std::panic::resume_unwind(panic);
    }
    if outlived {
        (
            Err(format!("the turn outlived its provider: {result:?}")),
            messages,
        )
    } else {
        (result, messages)
    }
}

#[cfg(unix)]
pub(super) fn wait_for(finished: &AtomicBool, what: &str, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + PROVIDER_LIMIT;
    while !done() {
        if finished.load(Ordering::SeqCst) {
            return false;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

#[cfg(unix)]
pub(super) fn append(path: &Path, lines: &[Value]) {
    use std::io::Write;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    for line in lines {
        writeln!(file, "{line}").unwrap();
    }
}

#[cfg(unix)]
pub(in crate::services::discord::router::message_handler) fn blocked_pipe_root() -> (
    crate::config::TestRuntimeRootGuard,
    [crate::config::TestEnvVarGuard; 3],
) {
    let root = crate::config::TestRuntimeRootGuard::new();
    let runtime_root = crate::services::discord::runtime_store::agentdesk_root().unwrap();
    let path = crate::runtime_layout::config_file_path(&runtime_root);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        "server: {}\ndata: {dir: data}\nagents: []\nproviders: {claude: {tui_hosting: false}}\n",
    )
    .unwrap();
    let set = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock;
    let config = set("AGENTDESK_CONFIG", path.as_os_str());
    let routing = set("ADK_INTAKE_ROUTING_MODE", "disabled".as_ref());
    let ready = set("ADK_TEST_CODEX_PROMOTE_READY", "1".as_ref());
    let boot = serde_json::from_value(serde_json::json!({"server": {}, "agents": [],
    "providers": {"claude": {"tui_hosting": false}}}))
    .unwrap();
    crate::services::tui_o::channel_policy::install(&boot).unwrap();
    crate::services::provider_hosting::install_provider_hosting_config(&boot);
    (root, [config, routing, ready])
}

#[cfg(unix)]
pub(in crate::services::discord::router::message_handler) async fn pipe_shared(
    port: u16,
) -> Arc<SharedData> {
    crate::services::discord::internal_api::init(port, None);
    let mut shared = crate::services::discord::make_shared_data_for_tests();
    let own = Arc::get_mut(&mut shared).unwrap();
    own.provider = ProviderKind::Claude;
    own.api_port = port;
    shared.settings.write().await.provider = ProviderKind::Claude;
    shared
}

#[cfg(unix)]
pub(in crate::services::discord::router::message_handler) async fn block_on_foreign_row(
    shared: &SharedData,
    channel: ChannelId,
    name: String,
    workspace: &std::path::Path,
) -> u64 {
    crate::services::discord::host_defer_gate::tests::map_channel(shared, channel, "").await;
    {
        let mut core = shared.core.lock().await;
        let session = core.sessions.get_mut(&channel).unwrap();
        session.channel_name = Some(name);
        session.current_path = Some(workspace.display().to_string());
    }
    let anchor = channel.get() + 90;
    let mut row = inflight::InflightTurnState::new(
        ProviderKind::Claude,
        channel.get(),
        None,
        0,
        0,
        anchor,
        "subagent report".to_owned(),
        None,
        None,
        None,
        None,
        0,
    );
    row.turn_source = inflight::TurnSource::ExternalInput;
    inflight::save_inflight_state_create_new(&row).expect("foreign inflight row");
    anchor
}

//! The stale-turn releases on every stored host case and tmux answer, from their entries.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use poise::serenity_prelude::{ChannelId, MessageId, UserId};

use super::*;
use crate::services::discord::admin_host_guard::tests::{ModeTmux, Tmux};
use crate::services::discord::health::HealthRegistry;
use crate::services::discord::host_defer_gate::tests::{map_channel, postgres};
use crate::services::discord::host_teardown_fixture_test_host::shared_on;
use crate::services::provider::CancelToken;
use crate::services::provider::cancel_token_cleanup::authority::TmuxBinding;

/// A turn on `channel` bound to `name`, if any, whose inflight row naming it went stale and
/// predates the finalizer id, so a writing load would backfill it.
async fn stale_turn(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    name: Option<&str>,
) -> Arc<CancelToken> {
    let token = Arc::new(CancelToken::new());
    let binding = name.map(|name| TmuxBinding::NameOnly {
        name: name.to_string(),
    });
    *token.tmux_binding.lock().unwrap() = binding;
    let message = MessageId::new(channel.get() + 1);
    let start = crate::services::discord::mailbox_try_start_turn;
    assert!(start(shared, channel, token.clone(), UserId::new(7), message).await);
    shared.restart.global_active.store(1, Ordering::Relaxed);
    let mut row = crate::services::discord::inflight::InflightTurnState::new(
        provider.clone(),
        channel.get(),
        None,
        1,
        message.get(),
        message.get() + 1,
        "stale turn fixture".to_string(),
        None,
        name.map(str::to_string),
        None,
        None,
        0,
    );
    let threshold = crate::services::discord::inflight::INFLIGHT_STALENESS_THRESHOLD_SECS as i64;
    let stale = chrono::Local::now() - chrono::Duration::seconds(threshold + 5);
    row.updated_at = stale.format("%Y-%m-%d %H:%M:%S").to_string();
    row.started_at = row.updated_at.clone();
    row.turn_nonce = token.turn_nonce().map(str::to_string);
    let mut wire = serde_json::to_value(&row).unwrap();
    wire.as_object_mut().unwrap().remove("finalizer_turn_id");
    let path = inflight_path(provider, channel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_vec_pretty(&wire).unwrap()).unwrap();
    token
}

fn inflight_path(provider: &ProviderKind, channel: ChannelId) -> std::path::PathBuf {
    let root = crate::services::discord::inflight::inflight_runtime_root().expect("runtime root");
    root.join(provider.as_str())
        .join(format!("{}.json", channel.get()))
}

/// The turn's inflight row as stored, byte for byte.
fn inflight_bytes(channel: ChannelId) -> Vec<u8> {
    std::fs::read(inflight_path(&ProviderKind::Claude, channel)).expect("inflight row")
}

/// Whether the turn still owns its mailbox, uncancelled, with its row and counter.
async fn turn_kept(shared: &Arc<SharedData>, channel: ChannelId, token: &Arc<CancelToken>) -> bool {
    let after = crate::services::discord::mailbox_snapshot(shared, channel).await;
    let owned = after
        .cancel_token
        .as_ref()
        .is_some_and(|t| Arc::ptr_eq(t, token));
    let row = crate::services::discord::inflight::load_inflight_state_read_only(
        &ProviderKind::Claude,
        channel.get(),
    );
    owned
        && !token.cancelled.load(Ordering::Relaxed)
        && row.is_some()
        && shared.restart.global_active.load(Ordering::Relaxed) == 1
}

/// A `provider` runtime on `pool` its own health registry snapshots.
async fn registered_runtime(
    pool: &sqlx::PgPool,
    provider: &ProviderKind,
) -> (Arc<SharedData>, Arc<HealthRegistry>) {
    let mut shared = shared_on(pool).await;
    shared.settings.write().await.provider = provider.clone();
    let registry = Arc::new(HealthRegistry::new());
    Arc::get_mut(&mut shared)
        .expect("an unshared runtime")
        .health_registry = (&registry).into();
    let name = provider.as_str().to_string();
    registry.register(name, shared.clone()).await;
    (shared, registry)
}

// ---- The THREAD-GUARD clean releases only the witnessed episode ----

use super::thread_guard_test_api::{clean, witness};

/// A confirmed-legacy OpenCode thread with stale turn A (finalizer id pinned) mapped from a parent:
/// the runtime, its registry, A's token and the parent.
async fn stale_thread(
    pool: &sqlx::PgPool,
    thread: ChannelId,
    label: &str,
) -> (
    Arc<SharedData>,
    Arc<HealthRegistry>,
    Arc<CancelToken>,
    ChannelId,
) {
    let provider = ProviderKind::OpenCode;
    let (shared, registry) = registered_runtime(pool, &provider).await;
    map_channel(&shared, thread, label).await;
    let token = stale_turn(&shared, &provider, thread, None).await;
    let path = inflight_path(&provider, thread);
    let mut row: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    row["finalizer_turn_id"] = row["user_msg_id"].clone();
    std::fs::write(&path, serde_json::to_vec_pretty(&row).unwrap()).unwrap();
    let parent = ChannelId::new(thread.get() + 10);
    shared.dispatch.thread_parents.insert(parent, thread);
    (shared, registry, token, parent)
}

fn legacy_row(channel: ChannelId) -> Option<Vec<u8>> {
    std::fs::read(inflight_path(&ProviderKind::OpenCode, channel)).ok()
}

fn mapped(shared: &SharedData, parent: ChannelId) -> Option<ChannelId> {
    (shared.dispatch.thread_parents.get(&parent)).map(|thread| *thread.value())
}

/// Whether `token` still holds `channel`, uncancelled.
async fn holds(shared: &Arc<SharedData>, channel: ChannelId, token: &Arc<CancelToken>) -> bool {
    let after = crate::services::discord::mailbox_snapshot(shared, channel).await;
    let owned = (after.cancel_token.as_ref()).is_some_and(|held| Arc::ptr_eq(held, token));
    owned && !token.cancelled.load(Ordering::Relaxed)
}

// Two cleans racing on one witness release A once: one counter decrement, one completion.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn thread_guard_racing_cleans_release_once_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = ModeTmux::install();
    tmux.serve(Tmux::Dead);
    let (db, pool) = postgres().await;
    let provider = ProviderKind::OpenCode;
    let thread = ChannelId::new(1_479_671_344_000_034_001);
    let (shared, _registry, token, parent) = stale_thread(&pool, thread, "i6199-race").await;
    shared.restart.global_active.store(2, Ordering::Relaxed);
    let w = witness(&shared, &provider, thread)
        .await
        .expect("an admitted stale thread");
    let mut rx = crate::services::discord::turn_completion_events::subscribe_turn_completion_events(
        shared.as_ref(),
    );

    let (a, b) = tokio::join!(
        clean(&shared, &provider, parent, thread, w.clone()),
        clean(&shared, &provider, parent, thread, w),
    );

    assert!(token.cancelled.load(Ordering::Relaxed));
    assert_eq!(shared.restart.global_active.load(Ordering::Relaxed), 1);
    let mut completions = 0;
    while let Ok(event) = rx.try_recv() {
        completions += usize::from(event.channel_id == thread && event.queue_is_eligible());
    }
    assert_eq!(completions, 1);
    assert_eq!([a, b].into_iter().filter(|released| *released).count(), 1);
    db.drop().await;
}


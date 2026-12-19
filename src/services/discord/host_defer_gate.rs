//! Host check for router, idle and resume paths that act on a channel's tmux name, or hold
//! none: Herdr, unknown or conflicting evidence defers before any kill, clear, evict or release.

use crate::services::session_host::{
    HostKindMarker, TmuxSourceAuthority, marker_is_tmux, read_host_kind_marker,
    with_tmux_source_authority,
};
use poise::serenity_prelude::ChannelId;
use sqlx::PgPool;
#[cfg(unix)]
use std::cell::RefCell;
#[cfg(unix)]
use std::collections::{HashMap, HashSet};
#[cfg(unix)]
use std::sync::{LazyLock, Mutex};

use super::SharedData;
use super::host_key_derivation::{
    derive_channel_session_key, derive_channel_session_name, derive_hosted_lookup, merge_lookups,
};
use super::inflight::{KeyedTeardown, keyed_teardown, teardown_for_lookup};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup, HostedLookupKey, load_hosted_execution_pg,
};
use crate::services::provider::ProviderKind;
use crate::services::session_host::host_decision::{HostDecision, host_decision};

/// The caller the guard's refusal log names for a channel-keyed check.
const CALLER: &str = "router_idle_host_check";

/// How long the rehydration pass waits for one row before it keeps the mirror.
#[cfg(unix)]
const MIRROR_LOOKUP_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether the runtime's row for `tmux_name` or for its channel keeps the caller off it.
/// A row not written yet, with no marker or inflight trace of another host, keeps main's path.
pub async fn channel_session_deferred(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: u64,
    tmux_name: &str,
) -> bool {
    let hashes = [shared.token_hash.clone()];
    let lookup = identity_lookup(shared, &hashes, None, provider, channel_id, tmux_name).await;
    kept(
        shared, lookup, provider, channel_id, None, tmux_name, CALLER,
    )
}

/// [`channel_session_deferred`] for a provider-wide pass, which one runtime runs for
/// every bot: each bot hash registered for the provider is read.
pub(super) async fn sweep_session_deferred(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: u64,
    tmux_name: &str,
) -> bool {
    let hashes = provider_hashes(shared, provider).await;
    let lookup = identity_lookup(shared, &hashes, None, provider, channel_id, tmux_name).await;
    kept(
        shared, lookup, provider, channel_id, None, tmux_name, CALLER,
    )
}

/// [`channel_session_deferred`] on the registered fallback name for a channel holding none;
/// unregistered, only a found legacy row, or no row with nothing in flight, admits it.
pub async fn nameless_channel_deferred(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: u64,
) -> bool {
    if !provider.uses_managed_tmux_backend() {
        return false;
    }
    // Test runtimes built without a pool predate the guard; production requires PostgreSQL.
    #[cfg(any(test, feature = "test-support"))]
    if shared.pg_pool.is_none() {
        return false;
    }
    let channel = ChannelId::new(channel_id);
    if let Some(name) = super::adk_session::registered_channel_fallback_name(channel, provider) {
        let tmux_name = provider.build_tmux_session_name(&name);
        return channel_session_deferred(shared, provider, channel_id, &tmux_name).await;
    }
    let gate = nameless_channel_gate(shared, provider, channel_id).await;
    let held = match &gate {
        Ok(KeyedTeardown::Cleared(_)) => false,
        Err(HostedLookup::Missing) => !unkeyed_and_idle(provider, channel_id),
        _ => true,
    };
    if held {
        tracing::warn!(
            caller = CALLER,
            channel_id,
            lookup = ?gate.as_ref().err(),
            "no channel name; promote held"
        );
    } else if gate.is_err() {
        tracing::info!(
            caller = CALLER,
            channel_id,
            "unkeyed idle channel with no row; promotes"
        );
    }
    held
}

/// The key of the channel's one row, found through its canonical identity, while that row is this
/// node's Claude execution returning to tmux; any other row or lookup gives none.
pub(super) async fn returning_session_key(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: u64,
) -> Option<String> {
    let pool = shared.pg_pool.as_ref()?;
    let hashes = provider_hashes(shared, provider).await;
    let key = derive_channel_session_key(pool, &hashes, provider, channel_id).await;
    let key = key.ok()?;
    let host = crate::services::turn_host::for_turn(Some(pool), provider, channel_id, Some(&key));
    matches!(host.await, crate::services::turn_host::TurnHost::Return(_)).then_some(key)
}

/// No registered fallback name lets a turn build the channel's session key, so its turns
/// write no row and run off tmux, and no inflight row is stored for it.
fn unkeyed_and_idle(provider: &ProviderKind, channel_id: u64) -> bool {
    let fallback = super::adk_session::registered_channel_fallback_name;
    let inflight = super::inflight::legacy_channel_state_result(provider, channel_id);
    fallback(ChannelId::new(channel_id), provider).is_none() && matches!(inflight, Ok(None))
}

/// The keyed gate on the name the channel's one row records under its own key, found
/// through every registered hash; no row, a failed read or two rows answer as the lookup.
async fn nameless_channel_gate(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: u64,
) -> Result<KeyedTeardown, HostedLookup> {
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Err(HostedLookup::Unknown("no postgres pool".to_string()));
    };
    let hashes = provider_hashes(shared, provider).await;
    let name = derive_channel_session_name(pool, &hashes, provider, channel_id).await?;
    let lookup = identity_lookup(shared, &hashes, None, provider, channel_id, &name).await;
    Ok(keyed(
        shared, lookup, provider, channel_id, None, &name, CALLER,
    ))
}

/// [`channel_session_deferred`] with the turn's own key read too; a turn with no key
/// keeps the name-only path its teardown keeps.
pub async fn turn_session_deferred(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: u64,
    session_key: Option<&str>,
    tmux_name: &str,
    caller: &str,
) -> bool {
    let Some(session_key) = session_key else {
        tracing::warn!(
            caller,
            tmux_name,
            "turn has no session key; host check skipped"
        );
        return false;
    };
    let hashes = [shared.token_hash.clone()];
    let exact = Some(session_key);
    let lookup = identity_lookup(shared, &hashes, exact, provider, channel_id, tmux_name).await;
    kept(
        shared, lookup, provider, channel_id, exact, tmux_name, caller,
    )
}

/// The bot hashes registered for `provider`, with the runtime's own.
async fn provider_hashes(shared: &SharedData, provider: &ProviderKind) -> Vec<String> {
    let mut hashes = match shared.health_registry() {
        Some(registry) => registry.registered_token_hashes(provider).await,
        None => Vec::new(),
    };
    hashes.push(shared.token_hash.clone());
    hashes.sort();
    hashes.dedup();
    hashes
}

/// Each hash's key for `tmux_name` and its `(provider, hash, channel)` row, plus the
/// caller's own key, merged: a row under another name or bot still decides.
async fn identity_lookup(
    shared: &SharedData,
    hashes: &[String],
    exact: Option<&str>,
    provider: &ProviderKind,
    channel_id: u64,
    tmux_name: &str,
) -> HostedLookup {
    let Some(pool) = shared.pg_pool.as_ref() else {
        return HostedLookup::Unknown("no postgres pool".to_string());
    };
    let derived = derive_hosted_lookup(pool, hashes, provider, channel_id, tmux_name).await;
    let Some(key) = exact else {
        return derived;
    };
    let exact = load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(key)).await;
    merge_lookups(vec![exact, derived])
}

/// Whether the keyed gate keeps the session on `lookup`.
fn kept(
    shared: &SharedData,
    lookup: HostedLookup,
    provider: &ProviderKind,
    channel_id: u64,
    exact: Option<&str>,
    tmux_name: &str,
    caller: &str,
) -> bool {
    let gate = keyed(
        shared, lookup, provider, channel_id, exact, tmux_name, caller,
    );
    matches!(gate, KeyedTeardown::Kept)
}

/// The keyed gate's answer on `lookup`, with the marker and inflight evidence it reads.
fn keyed(
    shared: &SharedData,
    lookup: HostedLookup,
    provider: &ProviderKind,
    channel_id: u64,
    exact: Option<&str>,
    tmux_name: &str,
    caller: &str,
) -> KeyedTeardown {
    let own =
        super::adk_session::build_namespaced_session_key(&shared.token_hash, provider, tmux_name);
    let key = exact.unwrap_or(&own);
    teardown_for_lookup(
        lookup,
        provider,
        channel_id,
        Some(key),
        tmux_name,
        None,
        caller,
    )
}

#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MirrorHost {
    Tmux(TmuxMirrorEpoch),
    Herdr(Option<String>),
    Deferred,
}

/// Local evidence checked under source authority before each target operation.
#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TmuxMirrorEpoch {
    generation: i64,
    nonce: Option<String>,
    pub marker_allows_eviction: bool,
}

#[cfg(unix)]
impl TmuxMirrorEpoch {
    pub fn capture(name: &str) -> Option<Self> {
        with_tmux_source_authority(name, Self::read)
    }

    fn read(authority: &TmuxSourceAuthority<'_>) -> Option<Self> {
        use crate::services::tmux_common::spawn_markers;
        use crate::services::tui_prompt_dedupe::binding_context::{
            SpawnNonceMarker, observe_spawn_nonce_marker,
        };
        let name = authority.session();
        let marker = read_host_kind_marker(name);
        let marker_allows_eviction = marker_is_tmux(&marker);
        if crate::services::tui_prompt_dedupe::herdr_listing(name).is_some()
            || !(marker_allows_eviction || matches!(marker, HostKindMarker::Unrecognized(_)))
        {
            return None;
        }
        let nonce = match observe_spawn_nonce_marker(name) {
            SpawnNonceMarker::Known(nonce) => Some(nonce),
            SpawnNonceMarker::Absent => None,
            SpawnNonceMarker::Unreadable => return None,
        };
        Some(Self {
            generation: spawn_markers::read_generation_file_mtime_ns(name),
            nonce,
            marker_allows_eviction,
        })
    }

    pub fn is_current(&self, authority: &TmuxSourceAuthority<'_>) -> bool {
        Self::read(authority).as_ref() == Some(self)
    }

    pub fn probe<T>(&self, name: &str, probe: impl FnOnce() -> T) -> Option<T> {
        with_tmux_source_authority(name, |authority| self.is_current(authority).then(probe))
    }

    fn retired_route_is_settled(
        &self,
        shared: &SharedData,
        provider: &ProviderKind,
        name: &str,
        binding: &crate::services::tui_prompt_dedupe::TuiRuntimeBinding,
        channel: ChannelId,
    ) -> bool {
        use crate::services::discord::outbound::{
            delivery_record::delivery_record_path, receipt_index::read_receipt_index_at,
        };
        use crate::services::tui_prompt_dedupe::binding_events::{BindingTarget, records_strict};
        use std::os::unix::fs::MetadataExt;
        use std::path::Path;

        let Some(nonce) = self.nonce.as_deref() else {
            return false;
        };
        let Ok(Ok(events)) = records_strict(channel.get()) else {
            return false;
        };
        let mut pane = events.iter().filter(|event| event.tmux_session == name);
        let Some(current) = pane.next_back() else {
            return false;
        };
        let source = match &current.new {
            BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } => source,
            _ => return false,
        };
        let exact = |event: &crate::services::tui_prompt_dedupe::binding_events::BindingEvent| {
            event.provider == provider.as_str()
                && event.channel_id == channel.get()
                && event.execution_nonce.as_deref() == Some(nonce)
                && event.old.as_ref().is_none_or(|old| old == source)
                && event.parent_hint.is_none()
                && match &event.new {
                    BindingTarget::Source(bound)
                    | BindingTarget::Resolved { source: bound, .. } => bound == source,
                    BindingTarget::Pending { .. } => matches!(
                        &current.new, BindingTarget::Resolved { pending_seq, .. } if *pending_seq == event.seq
                    ),
                    BindingTarget::Rejected { .. } => false,
                }
        };
        if !exact(current)
            || !pane.all(exact)
            || binding.session_id.as_deref() != Some(source.session_id.as_str())
            || Path::new(&binding.output_path) != source.path
            || Path::new(binding.relay_output_path()) != source.path
            || binding.relay_last_offset() != 0
            || !matches!(
                super::inflight::load_inflight_state_read_only_result(provider, channel.get()),
                Ok(None)
            )
            || shared
                .turn_finalizer
                .guarded_finish_residues()
                .contains_key(&channel)
            || super::terminal_delivery_custody::retains_channel(channel.get()) != Ok(false)
        {
            return false;
        }
        let Some(path) = delivery_record_path(provider, channel.get()) else {
            return false;
        };
        read_receipt_index_at(&path).no_pending_delivery()
            && std::fs::symlink_metadata(&source.path).is_ok_and(|meta| {
                meta.is_file()
                    && meta.len() == 0
                    && (meta.dev(), meta.ino()) == (source.dev, source.ino)
            })
    }

    pub fn evict_confirmed_orphan(
        &self,
        shared: &SharedData,
        provider: &ProviderKind,
        name: &str,
        binding: Option<&crate::services::tui_prompt_dedupe::TuiRuntimeBinding>,
        channels: (Option<u64>, u64),
        restored_owner: Option<ChannelId>,
    ) -> Option<()> {
        use crate::services::tui_prompt_dedupe as dedupe;
        let (mirror_channel, loss_channel) = channels;
        with_tmux_source_authority(name, |authority| {
            if !self.marker_allows_eviction
                || !self.is_current(authority)
                || shared.tmux_watchers.has_live_watcher_handle(name)
                || shared.tmux_watchers.owner_channel_for_tmux_session(name) != restored_owner
            {
                return None;
            }
            let forget_owner = restored_owner
                .zip(binding)
                .is_some_and(|(channel, binding)| {
                    self.retired_route_is_settled(shared, provider, name, binding, channel)
                });
            let removed = dedupe::evict_tmux_mirror_if_current_under_source_authority(
                authority,
                binding,
                mirror_channel,
            )?;
            if forget_owner && self.is_current(authority) {
                let registry = super::tmux_watcher_registry::lock_tmux_watcher_registry();
                if !shared.tmux_watchers.has_live_watcher_handle(name)
                    && shared.tmux_watchers.owner_channel_for_tmux_session(name) == restored_owner
                {
                    shared
                        .tmux_watchers
                        .clear_restored_owner_locked(&registry, name);
                }
            }
            if provider == &ProviderKind::Claude && binding.is_some() {
                dedupe::forget_hook_adopted_claude_session_id(name);
            }
            let permanent_loss_count = super::idle_relay_drift::record_confirmed_dead_orphan_loss(
                provider,
                name,
                loss_channel,
            );
            if removed {
                tracing::warn!(
                    tmux_session_name = name,
                    provider = provider.as_str(),
                    permanent_loss_count,
                    "evicted stale dedupe mirror for dead/orphaned TUI session"
                );
            }
            Some(())
        })
    }
}

#[cfg(unix)]
#[derive(Default)]
struct MirrorLookupObservation {
    providers: HashSet<ProviderKind>,
    timed_out: bool,
}

#[cfg(unix)]
static MIRROR_WARNED: LazyLock<Mutex<HashMap<String, MirrorLookupObservation>>> =
    LazyLock::new(Default::default);

#[cfg(unix)]
pub fn retain_mirror_lookup_warnings(provider: &ProviderKind, is_target: impl Fn(&str) -> bool) {
    MIRROR_WARNED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .retain(|name, observation| {
            if !is_target(name) {
                observation.providers.remove(provider);
            }
            !observation.providers.is_empty()
        });
}

#[cfg(unix)]
#[derive(Default)]
struct MirrorTimeoutPass {
    sessions: HashSet<String>,
    entered_timeout: bool,
}

#[cfg(unix)]
thread_local! {
    static MIRROR_TIMEOUT_PASS: RefCell<Option<MirrorTimeoutPass>> = const { RefCell::new(None) };
}

#[cfg(unix)]
const MIRROR_TIMEOUT_MESSAGE: &str = "host check timed out; mirror kept";

/// Scope the summary to one synchronous rehydration pass on the blocking pool.
#[cfg(unix)]
pub fn with_mirror_timeout_summary(provider: &ProviderKind, rehydrate: impl FnOnce()) {
    struct PassGuard<'a> {
        provider: &'a ProviderKind,
        previous: Option<MirrorTimeoutPass>,
    }
    impl Drop for PassGuard<'_> {
        fn drop(&mut self) {
            let pass = MIRROR_TIMEOUT_PASS.replace(self.previous.take());
            if let Some(pass) = pass.filter(|pass| pass.entered_timeout) {
                tracing::warn!(
                    provider = self.provider.as_str(),
                    timed_out_sessions = pass.sessions.len(),
                    "{MIRROR_TIMEOUT_MESSAGE}"
                );
            }
        }
    }

    let _pass = PassGuard {
        provider,
        previous: MIRROR_TIMEOUT_PASS.replace(Some(MirrorTimeoutPass::default())),
    };
    crate::logging::pg_census::path("turn_presence.rehydrate").in_scope(rehydrate);
}

#[cfg(unix)]
fn log_mirror_timeout(tmux_name: &str, entered_timeout: bool) {
    let in_pass = MIRROR_TIMEOUT_PASS.with_borrow_mut(|pass| {
        let Some(pass) = pass else { return false };
        pass.sessions.insert(tmux_name.to_owned());
        pass.entered_timeout |= entered_timeout;
        true
    });
    if !in_pass && entered_timeout {
        tracing::warn!(tmux_name, "{MIRROR_TIMEOUT_MESSAGE}");
    } else {
        tracing::debug!(tmux_name, "{MIRROR_TIMEOUT_MESSAGE}");
    }
}

/// Read the keyed guard's host evidence on the blocking pool before probing a pane.
#[cfg(unix)]
pub fn mirror_evict_admitted(
    shared: &SharedData,
    provider: &ProviderKind,
    tmux_name: &str,
    channel_hint: Option<u64>,
) -> MirrorHost {
    use crate::db::dispatched_sessions::hosted_execution::HostedRecord;
    use crate::services::session_host::HostKind;

    let epoch = TmuxMirrorEpoch::capture(tmux_name);
    let tmux_admission = || epoch.clone().map_or(MirrorHost::Deferred, MirrorHost::Tmux);
    // Test runtimes built without a pool predate the guard; production requires PostgreSQL.
    #[cfg(any(test, feature = "test-support"))]
    if shared.pg_pool.is_none() {
        return tmux_admission();
    }
    let gate = async {
        use crate::services::agent_protocol::RuntimeHandoffKind;
        use crate::services::{tmux_common, tui_prompt_dedupe as dedupe};

        // Use local identity evidence here: a tmux environment read is itself a probe.
        let recorded =
            crate::services::provider::parse_provider_and_channel_from_tmux_name(tmux_name)
                .map(|(provider, _)| provider);
        let kind = dedupe::runtime_binding_for_tmux_session(tmux_name)
            .map(|binding| binding.runtime_kind)
            .or_else(|| tmux_common::resolve_tmux_runtime_kind_marker(tmux_name));
        let provider = recorded.as_ref().unwrap_or(match kind {
            Some(RuntimeHandoffKind::ClaudeTui) => &ProviderKind::Claude,
            Some(RuntimeHandoffKind::CodexTui) => &ProviderKind::Codex,
            _ => provider,
        });
        let channel = dedupe::owner_channel_for_tmux_session(tmux_name)
            .or(channel_hint)
            .unwrap_or(0);
        let hashes = provider_hashes(shared, provider).await;
        use tracing::Instrument as _;
        let label = if MIRROR_TIMEOUT_PASS.with_borrow(Option::is_some) {
            "host_defer.mirror.rehydrate"
        } else {
            "host_defer.mirror"
        };
        let lookup = identity_lookup(shared, &hashes, None, provider, channel, tmux_name)
            .instrument(crate::logging::pg_census::path(label))
            .await;
        let key = super::adk_session::build_namespaced_session_key(
            &shared.token_hash,
            provider,
            tmux_name,
        );
        match super::inflight::mirror_host_for_lookup(&lookup, provider, channel, &key, tmux_name) {
            Some(HostKind::Tmux) => Some(tmux_admission()),
            Some(HostKind::Herdr) => {
                let nonce = match lookup {
                    HostedLookup::Found(row) => match row.record {
                        HostedRecord::Known(record) => Some(record.execution_nonce),
                        _ => None,
                    },
                    _ => None,
                };
                Some(MirrorHost::Herdr(nonce))
            }
            _ => None,
        }
    };
    enum LookupFailure {
        Timeout,
        Other(&'static str),
    }

    let result = match tokio::runtime::Handle::try_current() {
        Ok(handle) => match handle
            .block_on(async { tokio::time::timeout(MIRROR_LOOKUP_BUDGET, gate).await })
        {
            Ok(Some(host)) => Ok(host),
            Ok(_) => Err(LookupFailure::Other("host check inconclusive; mirror kept")),
            Err(_) => Err(LookupFailure::Timeout),
        },
        Err(_) => Err(LookupFailure::Other(
            "no runtime for the host check; mirror kept",
        )),
    };
    let mut warned = MIRROR_WARNED
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    match result {
        Ok(host) => {
            warned.remove(tmux_name);
            host
        }
        Err(failure) => {
            let observation = warned.entry(tmux_name.to_owned()).or_default();
            let first = observation.providers.is_empty();
            observation.providers.insert(provider.clone());
            let timed_out = matches!(failure, LookupFailure::Timeout);
            let entered_timeout = timed_out && !observation.timed_out;
            observation.timed_out = timed_out;
            drop(warned);
            match failure {
                LookupFailure::Timeout => log_mirror_timeout(tmux_name, entered_timeout),
                LookupFailure::Other(message) if first => tracing::warn!(tmux_name, "{message}"),
                LookupFailure::Other(_) => {}
            }
            MirrorHost::Deferred
        }
    }
}

/// Why a `/resume` of `session_key` may not touch its session: anything but a found
/// legacy row with no host trace. A row with no runtime channel reads no inflight row.
pub async fn resume_host_refusal(
    pool: &PgPool,
    provider: Option<&ProviderKind>,
    channel_id: Option<ChannelId>,
    session_key: &str,
    tmux_name: &str,
) -> Option<String> {
    let Some(provider) = provider else {
        return Some("the session's provider is unknown".to_string());
    };
    let channel = channel_id.map_or(0, ChannelId::get);
    let caller = "session_resume";
    let key = Some(session_key);
    let gate = keyed_teardown(Some(pool), provider, channel, key, tmux_name, None, caller);
    resume_refusal_for_verdict(gate.await)
}

/// Explain the keyed guard's decision to read-only and resume callers.
pub fn resume_refusal_for_verdict(verdict: KeyedTeardown) -> Option<String> {
    match verdict {
        KeyedTeardown::Cleared(_) => None,
        KeyedTeardown::RowMissing => Some("the session has no sessions row".to_string()),
        KeyedTeardown::Kept => Some("the session is not a legacy tmux session".to_string()),
    }
}

/// The host `channel`'s operation acts on now, read with this runtime's database and token.
pub async fn host_decision_of(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: u64,
) -> HostDecision {
    let pool = shared.pg_pool.as_ref();
    let token = Some(shared.token_hash.as_str());
    host_decision(pool, token, Some(provider), channel_id).await
}

/// Why `channel`'s tmux session is left as it is: a Herdr host, or no host decided.
pub async fn configured_refusal(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: u64,
) -> Option<String> {
    host_decision_of(shared, provider, channel_id)
        .await
        .tmux_refusal()
}

#[cfg(all(any(test, feature = "test-support"), unix))]
#[path = "host_defer_gate_fixture_test_support.rs"]
pub mod tests;

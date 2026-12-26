pub mod binding_context;
pub mod binding_events;
pub mod hosted_source;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
#[cfg(not(any(test, feature = "test-support")))]
use std::time::Instant;
#[cfg(any(test, feature = "test-support"))]
pub use test_clock::Instant;
use tokio::sync::broadcast;

use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::tui_prompt_control::{
    classify_local_only_slash_control, is_start_anchored_task_notification_prompt,
};
use chrono::{DateTime, Utc};

mod synthetic_prompt;
use self::synthetic_prompt::{
    is_codex_agents_md_prompt, is_environment_context_prompt,
    is_synthetic_tui_user_prompt_for_provider, reject_synthetic_claude_user_prompt,
    reject_synthetic_tui_user_prompt,
};

const RECENT_OBSERVED_TTL: Duration = Duration::from_secs(30);
const SESSION_MAPPING_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const PROMPT_ANCHOR_TTL: Duration = Duration::from_secs(30 * 60);
const PROMPT_ANCHOR_SUBMIT_TTL: Duration = Duration::from_secs(4 * 60 * 60);
const OBSERVED_PROMPT_BUFFER: usize = 128;
const RELAYED_ENTRY_ID_RING_CAP: usize = 512;

static STATE: LazyLock<Mutex<TuiPromptDedupeState>> =
    LazyLock::new(|| Mutex::new(TuiPromptDedupeState::default()));
#[cfg(any(test, feature = "test-support"))]
pub static TEST_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
#[cfg(any(test, feature = "test-support"))]
pub fn run_serial_test(future: impl std::future::Future<Output = ()>) {
    crate::test_support::serial_runtime::run(
        || TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner()),
        future,
    );
}
static OBSERVED_PROMPTS: LazyLock<broadcast::Sender<ObservedTuiPrompt>> =
    LazyLock::new(|| broadcast::channel(OBSERVED_PROMPT_BUFFER).0);

static SSH_DIRECT_OBSERVATION_GENERATION: AtomicU64 = AtomicU64::new(1);

pub const SSH_DIRECT_OBSERVATION_GENERATION_UNRECORDED: u64 = 0;

fn next_ssh_direct_observation_generation() -> u64 {
    SSH_DIRECT_OBSERVATION_GENERATION.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedTuiPrompt {
    pub provider: String,
    pub tmux_session_name: String,
    pub prompt: String,
    pub source_event_id: Option<String>,
    pub observed_at: DateTime<Utc>,
    pub ssh_direct_observation_generation: u64,
    pub hook_prompt_id: Option<String>,
    pub native_turn_id: Option<String>,
    pub steer_echo: bool,
    pub hosted_source: Option<hosted_source::HostedSourcePin>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TuiRuntimeBinding {
    pub runtime_kind: RuntimeHandoffKind,
    pub output_path: String,
    pub relay_output_path: Option<String>,
    pub input_fifo_path: Option<String>,
    pub session_id: Option<String>,
    pub last_offset: u64,
    pub relay_last_offset: Option<u64>,
}

impl TuiRuntimeBinding {
    pub fn claude(output_path: String, session_id: Option<String>, last_offset: u64) -> Self {
        Self::new(
            RuntimeHandoffKind::ClaudeTui,
            output_path,
            session_id,
            last_offset,
            (None, None),
        )
    }

    pub fn codex(
        path: impl AsRef<Path>,
        session_id: Option<String>,
        last_offset: u64,
        relay: (Option<String>, Option<u64>),
    ) -> Self {
        let path = path.as_ref().display().to_string();
        Self::new(
            RuntimeHandoffKind::CodexTui,
            path,
            session_id,
            last_offset,
            relay,
        )
    }

    fn new(
        runtime_kind: RuntimeHandoffKind,
        output_path: String,
        session_id: Option<String>,
        last_offset: u64,
        (relay_output_path, relay_last_offset): (Option<String>, Option<u64>),
    ) -> Self {
        Self {
            runtime_kind,
            output_path,
            session_id,
            last_offset,
            relay_output_path,
            relay_last_offset,
            input_fifo_path: None,
        }
    }

    pub fn relay_output_path(&self) -> &str {
        self.relay_output_path
            .as_deref()
            .filter(|path| !path.trim().is_empty())
            .unwrap_or(&self.output_path)
    }

    pub fn relay_last_offset(&self) -> u64 {
        self.relay_last_offset.unwrap_or(self.last_offset)
    }
}

#[derive(Clone, Debug)]
struct TimedValue<T> {
    value: T,
    recorded_at: Instant,
}

#[derive(Default)]
struct TuiPromptDedupeState {
    recent_observed_by_tmux: HashMap<PromptKey, VecDeque<TimedValue<String>>>,
    tmux_by_provider_session: HashMap<PromptKey, TimedValue<String>>,
    channel_by_tmux: HashMap<String, TimedValue<u64>>,
    runtime_by_tmux: HashMap<String, TimedValue<TuiRuntimeBinding>>,
    relayed_entry_ids_by_tmux: HashMap<PromptKey, VecDeque<TimedValue<String>>>,
    native_turn_by_tmux: HashMap<PromptKey, TimedValue<NativeTurnSlot>>,
    injected_steer_by_tmux: HashMap<PromptKey, VecDeque<TimedValue<InjectedSteer>>>,
    #[cfg(unix)]
    codex_restore_by_tmux: HashMap<String, runtime_binding::RestorePlan>,
}

#[derive(Clone, Debug)]
struct NativeTurnSlot {
    turn: String,
    observed_by: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct PromptKey {
    provider: String,
    key: String,
}

impl PromptKey {
    fn valid(provider: &str, tmux: &str) -> Option<Self> {
        let key = Self::new(provider, tmux);
        (!key.provider.is_empty() && !key.key.is_empty()).then_some(key)
    }

    fn new(provider: &str, key: &str) -> Self {
        Self {
            provider: normalize_provider(provider),
            key: key.trim().to_string(),
        }
    }
}

mod extract;
mod injected_steer;
mod observation;
#[cfg(unix)]
pub mod observer_publication;
mod prompt_identity;
mod runtime_binding;
mod session_rotation;
mod shadow_peek;
mod state;

pub use session_rotation::*;
pub use shadow_peek::peek_tmux_runtime_binding;
pub(crate) use shadow_peek::try_peek_transcript_paths;

pub(crate) use extract::is_discord_relayed_user_prompt;
pub(in crate::services) use extract::starts_with_xmlish_tag;
pub use extract::*;
use extract::{
    is_user_prefixed_subagent_notification_machine_event, normalize_provider,
    record_relayed_entry_id, relayed_entry_id_already_seen, take_or_record_recent_observed_prompt,
};
pub use injected_steer::retain_injected_steer;
use injected_steer::{Claim, InjectedSteer, claim_injected_steer};
pub use injected_steer::{register_injected_steer, withdraw_injected_steer};
#[cfg(any(test, feature = "test-support"))]
pub use observation::*;
#[cfg(any(test, feature = "test-support"))]
pub use prompt_identity::age_observed_prompt_records_for_tests;
pub use prompt_identity::extract_prompt_id_from_hook_payload;
pub use runtime_binding::*;
#[cfg(test)]
pub(crate) use state::assert_marker_publication_unlocked_for_tests;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use state::{expired_session_mapping_stamp_for_tests, with_tmux_entries_for_tests};

#[cfg(all(test, unix))]
#[path = "tui_prompt_dedupe/pending_tests.rs"]
mod adoption_tests;
#[cfg(test)]
mod injected_steer_tests;
#[cfg(test)]
mod tests;

#[cfg(any(test, feature = "test-support"))]
mod test_clock {
    use super::*;
    use std::ops::{Add, AddAssign, Sub, SubAssign};

    static OFFSET: Mutex<Duration> = Mutex::new(Duration::ZERO);
    static BEFORE_BOOT_UNDATABLE: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    fn offset() -> std::sync::MutexGuard<'static, Duration> {
        OFFSET.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    pub struct Instant(std::time::Instant);

    impl Instant {
        pub fn now() -> Self {
            Self(std::time::Instant::now() + *offset())
        }

        pub fn reset() {
            *offset() = Duration::ZERO;
            BEFORE_BOOT_UNDATABLE.store(false, Ordering::SeqCst);
        }

        pub fn refuse_dates_before_boot() {
            BEFORE_BOOT_UNDATABLE.store(true, Ordering::SeqCst);
        }

        pub fn advance(by: Duration) {
            *offset() += by;
        }

        pub fn elapsed(self) -> Duration {
            Self::now().duration_since(self)
        }

        pub fn duration_since(self, earlier: Self) -> Duration {
            self.0.duration_since(earlier.0)
        }

        pub fn checked_sub(self, by: Duration) -> Option<Self> {
            if BEFORE_BOOT_UNDATABLE.load(Ordering::SeqCst) {
                return None;
            }
            self.0.checked_sub(by).map(Self)
        }
    }

    impl Add<Duration> for Instant {
        type Output = Self;
        fn add(self, by: Duration) -> Self {
            Self(self.0 + by)
        }
    }
    impl AddAssign<Duration> for Instant {
        fn add_assign(&mut self, by: Duration) {
            self.0 += by;
        }
    }
    impl Sub<Duration> for Instant {
        type Output = Self;
        fn sub(self, by: Duration) -> Self {
            Self(self.0 - by)
        }
    }
    impl SubAssign<Duration> for Instant {
        fn sub_assign(&mut self, by: Duration) {
            self.0 -= by;
        }
    }

    impl TuiPromptDedupeState {
        pub(super) fn aged_stamp_for_tests(&mut self, age: Duration) -> Instant {
            let recorded = Instant::now();
            macro_rules! shift {
                ($($field:ident),*) => { $(
                    for entry in self.$field.values_mut() { entry.recorded_at += age; }
                )* };
            }
            macro_rules! shift_queues {
                ($($field:ident),*) => { $(
                    for queue in self.$field.values_mut() {
                        for entry in queue { entry.recorded_at += age; }
                    }
                )* };
            }
            shift!(tmux_by_provider_session, channel_by_tmux, runtime_by_tmux);
            shift_queues!(
                recent_observed_by_tmux,
                relayed_entry_ids_by_tmux,
                injected_steer_by_tmux
            );
            *offset() += age;
            recorded
        }
    }
}

fn with_dedupe_key<R: Default>(
    provider: &str,
    tmux: &str,
    op: impl FnOnce(&mut TuiPromptDedupeState, PromptKey) -> R,
) -> R {
    let Some(key) = PromptKey::valid(provider, tmux) else {
        return R::default();
    };
    op(&mut live_state(), key)
}
fn live_state() -> std::sync::MutexGuard<'static, TuiPromptDedupeState> {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.purge_expired();
    state
}

pub mod terminal_sources {
    use std::collections::{HashMap, VecDeque};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use poise::serenity_prelude::{ChannelId, MessageId};
    use serde::{Deserialize, Serialize};

    use crate::domain::provider::ProviderKind;

    pub const MEMORY_CAP: usize = 512;
    pub const MEMORY_TTL: Duration = Duration::from_secs(15 * 60);

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum InjectionOutcome {
        Observed,
        Unconfirmed,
    }

    #[derive(Default)]
    struct SourceTable {
        terminal: HashMap<u64, (ChannelId, InjectionOutcome, Instant)>,
        order: VecDeque<(u64, Instant)>,
    }

    fn fresh(at: Instant, now: Instant) -> bool {
        now.saturating_duration_since(at) < MEMORY_TTL
    }

    impl SourceTable {
        fn prune(&mut self, now: Instant) {
            while let Some(&(id, at)) = self.order.front() {
                if fresh(at, now) && self.terminal.len() <= MEMORY_CAP {
                    break;
                }
                self.order.pop_front();
                if self.terminal.get(&id).is_some_and(|entry| entry.2 == at) {
                    self.terminal.remove(&id);
                }
            }
        }

        fn fresh_terminal(&self, message: u64, now: Instant) -> Option<InjectionOutcome> {
            let entry = self.terminal.get(&message);
            entry
                .filter(|entry| fresh(entry.2, now))
                .map(|entry| entry.1)
        }
    }

    static TABLE: OnceLock<Mutex<HashMap<String, SourceTable>>> = OnceLock::new();

    fn lock_table(
        table: &Mutex<HashMap<String, SourceTable>>,
    ) -> std::sync::MutexGuard<'_, HashMap<String, SourceTable>> {
        table
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn note_terminal(
        provider: &ProviderKind,
        channel: ChannelId,
        message: Option<MessageId>,
        outcome: InjectionOutcome,
        now: Instant,
    ) {
        let Some(message) = message else {
            return;
        };
        let mut tables = lock_table(TABLE.get_or_init(|| Mutex::new(HashMap::new())));
        let table = tables.entry(provider.as_str().to_string()).or_default();
        let id = message.get();
        if table.terminal.insert(id, (channel, outcome, now)).is_some() {
            table.order.retain(|slot| slot.0 != id);
        }
        table.order.push_back((id, now));
        table.prune(now);
    }

    pub fn terminal(
        provider: Option<&ProviderKind>,
        message: MessageId,
        now: Instant,
    ) -> Option<InjectionOutcome> {
        let live = |table: &mut SourceTable| {
            table.prune(now);
            table.fresh_terminal(message.get(), now)
        };
        find(provider, live)
    }

    fn find<T>(
        provider: Option<&ProviderKind>,
        mut pick: impl FnMut(&mut SourceTable) -> Option<T>,
    ) -> Option<T> {
        let mut tables = lock_table(TABLE.get()?);
        let found = match provider {
            Some(provider) => tables.get_mut(provider.as_str()).and_then(&mut pick),
            None => tables.values_mut().find_map(&mut pick),
        };
        tables.retain(|_, table| !table.terminal.is_empty());
        found
    }

    pub fn memory_terminals(provider: &ProviderKind, now: Instant) -> Vec<(u64, InjectionOutcome)> {
        let Some(table) = TABLE.get() else {
            return Vec::new();
        };
        let mut tables = lock_table(table);
        let Some(table) = tables.get_mut(provider.as_str()) else {
            return Vec::new();
        };
        table.prune(now);
        let live = table
            .terminal
            .iter()
            .filter(|(_, entry)| fresh(entry.2, now));
        live.map(|(id, entry)| (*id, entry.1)).collect()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn table_built() -> bool {
        TABLE.get().is_some()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn age(provider: &ProviderKind, message: u64, by: Duration) {
        let Some(table) = TABLE.get() else {
            return;
        };
        let mut tables = lock_table(table);
        if let Some(table) = tables.get_mut(provider.as_str()) {
            let back = |at: Instant| at.checked_sub(by).expect("aged instant");
            if let Some(entry) = table.terminal.get_mut(&message) {
                entry.2 = back(entry.2);
            }
            for slot in table.order.iter_mut().filter(|slot| slot.0 == message) {
                slot.1 = back(slot.1);
            }
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn order_slots(provider: &ProviderKind, message: u64) -> usize {
        let Some(table) = TABLE.get() else {
            return 0;
        };
        let tables = lock_table(table);
        let Some(table) = tables.get(provider.as_str()) else {
            return 0;
        };
        table.order.iter().filter(|slot| slot.0 == message).count()
    }
}

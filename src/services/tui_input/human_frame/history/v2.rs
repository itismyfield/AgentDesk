//! Queue-owned frame registrations; passive evidence never consumes a live slot.
use super::*;
use crate::services::process_boot::{Gauge, cache};
use serde_json::{Value, json};
use std::num::NonZeroU64;
use std::sync::{Arc, Mutex};

#[cfg(unix)]
mod channel_views;
mod collision;
mod journal;
mod migration;
pub mod native;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod native_support;
#[cfg(all(test, unix))]
pub(crate) mod native_tests;
mod read_stamp;
pub(super) mod reader;
mod retention;
mod slots;
pub mod transcript_evidence;
#[cfg(any(test, feature = "test-support"))]
mod writer_test_support;
use slots::Slots;
#[cfg(any(test, feature = "test-support"))]
pub use writer_test_support::{in_attempt, seed_old_entry, seed_old_receipt};

pub use crate::domain::human_input::native_source::{Expected, Extra, Key, Source};

#[derive(Clone, Serialize, Deserialize)]
struct Frame {
    author: String,
    hash: String,
    body_hash: String,
    class_hash: String,
    header: String,
    screen_prefix: String,
}
impl Frame {
    fn new(author: &str, text: &str) -> Self {
        Self {
            author: author.into(),
            hash: hash(text),
            class_hash: hash(text.trim()),
            body_hash: hash(text.split_once(']').map_or("", |(_, tail)| {
                tail.strip_prefix(' ')
                    .or_else(|| tail.strip_prefix('\n'))
                    .unwrap_or(tail)
            })),
            header: text
                .split_once(']')
                .map_or(text, |(head, _)| head)
                .to_string()
                + "]",
            screen_prefix: screen_prefix(text),
        }
    }
    fn bind(&self, key: &Key, source: &Source) -> Entry {
        Entry {
            id: key.nonce().unwrap_or_default().into(),
            provider: source.provider.clone(),
            session: source.target["owner"].as_str().unwrap_or_default().into(),
            path: source.transcript.clone(),
            file: source.file,
            offset: source.offset,
            author: self.author.clone(),
            hash: self.hash.clone(),
            body_hash: self.body_hash.clone(),
            class_hash: self.class_hash.clone(),
            header: self.header.clone(),
            screen_prefix: self.screen_prefix.clone(),
            events: vec![],
            append: None,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Registration {
    namespace: String,
    key: Key,
    frame: Frame,
    #[serde(default)]
    source: Option<Source>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    native_settlement: Option<native::Settlement>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Bound {
    #[serde(flatten)]
    entry: Entry,
    registration: Registration,
}
#[derive(Clone)]
struct Passive {
    registration: Option<Registration>,
    entry: Option<Entry>,
    state: String,
    retired_at: Option<u64>,
}
#[derive(Clone)]
struct Digested<T> {
    value: T,
    registered_at: Option<NonZeroU64>,
}
impl<T> From<T> for Digested<T> {
    fn from(value: T) -> Self {
        Self {
            value,
            registered_at: None,
        }
    }
}
impl<T> std::ops::Deref for Digested<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}
impl<T> std::ops::DerefMut for Digested<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.value
    }
}
impl Passive {
    /// Settled or abandoned queue evidence keeps every key and matched field; only display text no
    /// reader of it reads is emptied. Migrated V1 and retained entries keep everything.
    fn compact(&mut self) {
        if !matches!(self.state.as_str(), "settled" | collision::ABANDONED) {
            return;
        }
        let Some(registration) = self.registration.as_mut() else {
            return;
        };
        let frame = &mut registration.frame;
        let mut texts = vec![
            &mut frame.author,
            &mut frame.body_hash,
            &mut frame.header,
            &mut frame.screen_prefix,
        ];
        if let Some(entry) = self.entry.as_mut() {
            texts.extend([
                &mut entry.author,
                &mut entry.body_hash,
                &mut entry.header,
                &mut entry.screen_prefix,
            ]);
        }
        // Drop the allocation too: `clear` would keep every compacted frame's bytes resident.
        texts.into_iter().for_each(|text| *text = String::new());
    }
}
#[derive(Default, Serialize, Deserialize)]
struct Snapshot {
    version: u32,
    live: Slots<Bound>,
    #[serde(default)]
    planned: Slots<Registration>,
    passive: Slots<Digested<Passive>>,
}
impl Snapshot {
    fn locate(&self, namespace: &str, key: &Key) -> Option<(&Registration, Option<&Entry>)> {
        if let Some(at) = self.live.find(namespace, key) {
            return Some((&self.live[at].registration, Some(&self.live[at].entry)));
        }
        if let Some(at) = self.planned.find(namespace, key) {
            return Some((&self.planned[at], None));
        }
        let passive = &self.passive[self.passive.find(namespace, key)?];
        Some((passive.registration.as_ref()?, passive.entry.as_ref()))
    }
    /// The queue proved this attempt was never sent, so no native row can be its own.
    fn abandoned(&self, namespace: &str, key: &Key) -> bool {
        (self.passive.positions(namespace, key))
            .any(|at| self.passive[at].state == collision::ABANDONED)
    }
    fn entries(&self) -> impl Iterator<Item = (Option<&Registration>, &Entry)> {
        self.live
            .iter()
            .map(|b| (Some(&b.registration), &b.entry))
            .chain(
                self.passive
                    .iter()
                    .filter_map(|p| p.entry.as_ref().map(|e| (p.registration.as_ref(), e))),
            )
    }
}

type PendingPublication = Option<(blake3::Hash, blake3::Hash)>;
const CANDIDATE_UNCONFIRMED: &str = "history candidate durability unconfirmed";
const PUBLICATION_UNCONFIRMED: &str = "history publication unconfirmed; preserve registration";

#[derive(Clone)]
pub struct Registry {
    path: PathBuf,
    cached: Arc<Mutex<read_stamp::Cache>>,
    /// (old, candidate) of a publication whose durability is unconfirmed.
    pending: Arc<Mutex<PendingPublication>>,
    /// When a blocking transaction last pruned retired evidence.
    pruned: Arc<Mutex<Option<std::time::Instant>>>,
    #[cfg(any(test, feature = "test-support"))]
    /// Active slot limit for this handle; only tests lower it below `CAPACITY`.
    capacity: usize,
}
impl Registry {
    pub fn at(path: PathBuf) -> Self {
        Self {
            path,
            cached: Arc::default(),
            pending: Arc::new(Mutex::new(None)),
            pruned: Arc::default(),
            #[cfg(any(test, feature = "test-support"))]
            capacity: CAPACITY,
        }
    }
    pub fn runtime() -> Result<Self, String> {
        Ok(Self::shared(path()?))
    }
    /// The process's one handle for `path`: callers share its parse cache, unconfirmed publication
    /// and in-process lock instead of reparsing and re-encoding the whole file on every call.
    pub fn shared(path: PathBuf) -> Self {
        static SHARED: std::sync::LazyLock<Mutex<std::collections::HashMap<PathBuf, Registry>>> =
            std::sync::LazyLock::new(Default::default);
        static GAUGE: Gauge<{ cache::REGISTRY }> = Gauge::new();
        let mut shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
        let registry = shared
            .entry(path.clone())
            .or_insert_with(|| Self::at(path))
            .clone();
        let paths: usize = shared.keys().map(|path| path.as_os_str().len()).sum();
        GAUGE.set(
            shared.len(),
            shared.len() * size_of::<(PathBuf, Registry)>() + paths,
        );
        registry
    }
    #[track_caller]
    fn locked<T>(
        &self,
        check: impl FnOnce(&Snapshot) -> Result<(), String>,
        apply: impl FnOnce(&mut Snapshot) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut cached = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        std::fs::create_dir_all(self.path.parent().ok_or("history parent missing")?)
            .map_err(|e| e.to_string())?;
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.path.with_extension("lock"))
            .map_err(|e| e.to_string())?;
        lock.lock().map_err(|e| e.to_string())?;
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let present =
            self.refresh_transaction_cache(&mut cached, &mut pending, CANDIDATE_UNCONFIRMED)?;
        check(cached.state().ok_or("history cache unavailable")?)?;
        let state = cached.state_mut().ok_or("history cache unavailable")?;
        let pruned = present && self.prune_due(state);
        let result = apply(state).and_then(|result| {
            self.commit_journal(&mut cached, &mut pending)?;
            if pruned {
                cached.reap_orphans(&self.path);
            }
            Ok(result)
        });
        if result.is_err() {
            cached.clear();
            if pruned {
                *self
                    .pruned
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = None;
            }
        }
        result
    }
    #[track_caller]
    fn inspect<T>(&self, apply: impl FnOnce(&Snapshot) -> Result<T, String>) -> Result<T, String> {
        self.inspect_cache(|cache| apply(cache.state().ok_or("history cache missing")?))
    }
    #[track_caller]
    fn inspect_cache<T>(
        &self,
        apply: impl FnOnce(&mut read_stamp::Cache) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut cache = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        let mut options = std::fs::File::options();
        options.read(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
        let _lock = match options.open(self.path.with_extension("lock")) {
            Ok(lock) => {
                if !lock.metadata().map_err(|e| e.to_string())?.is_file() {
                    return Err("history lock is not a regular file".into());
                }
                lock.lock_shared().map_err(|e| e.to_string())?;
                Some(lock)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.to_string()),
        };
        cache.refresh(&self.path, std::time::SystemTime::now(), read_stamp::fstat)?;
        apply(&mut cache)
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn json(&self) -> Result<Value, String> {
        self.inspect(|state| serde_json::to_value(state).map_err(|e| e.to_string()))
    }
}

#[derive(Clone)]
struct Context {
    ticket: Box<native::Ticket>,
    frame_hash: String,
    class_hash: String,
    namespace: String,
    #[cfg(unix)]
    registrations: Option<Arc<[native::Shared]>>,
}
thread_local! { static CONTEXT: std::cell::RefCell<Option<Context>> = const { std::cell::RefCell::new(None) }; }
struct Scope(Option<Context>);
impl Drop for Scope {
    fn drop(&mut self) {
        CONTEXT.with(|slot| *slot.borrow_mut() = self.0.take());
    }
}
fn context() -> Option<Context> {
    CONTEXT.with(|slot| slot.borrow().clone())
}
fn with_context<T>(context: Context, f: impl FnOnce() -> T) -> T {
    let previous = CONTEXT.with(|slot| slot.replace(Some(context)));
    let _scope = Scope(previous);
    f()
}
#[cfg(unix)]
pub fn with_channel_attempt<T>(
    namespace: &str,
    ticket: &native::Ticket,
    frame: &str,
    registrations: Option<Arc<[native::Shared]>>,
    f: impl FnOnce() -> T,
) -> Result<T, String> {
    Ok(with_context(
        Context {
            ticket: Box::new(ticket.clone()),
            frame_hash: hash(frame),
            class_hash: hash(frame.trim()),
            namespace: namespace.into(),
            registrations,
        },
        f,
    ))
}

#[cfg(unix)]
pub fn scoped_channel_ticket() -> Result<(String, native::Ticket), String> {
    let context = context().ok_or("native attempt scope unavailable")?;
    Ok((context.namespace, *context.ticket))
}

#[cfg(unix)]
pub(super) fn known_prepared_source_frame(path: &Path, offset: u64, frame: &str) -> Option<bool> {
    let c = context()?;
    let registrations = c.registrations?;
    let Some(current) = c.ticket.source.as_ref().filter(|s| s.transcript == path) else {
        return Some(false);
    };
    let hashes = class_hashes(frame);
    Some(registrations.iter().any(|reg| {
        reg.namespace == c.namespace
            && reg.ticket.channel_id == c.ticket.channel_id
            && !reg.not_sent
            && hashes.contains(&reg.frame_hash)
            && reg.ticket.source.as_ref().is_some_and(|source| {
                source.provider == current.provider
                    && source.target == current.target
                    && source.session_id == current.session_id
                    && source.transcript == current.transcript
                    && source.file == current.file
                    && source.offset <= offset
            })
    }))
}

impl Context {
    fn source(&self) -> Result<&Source, String> {
        let source = self.ticket.source.as_ref();
        source.ok_or_else(|| "native attempt source unavailable".into())
    }

    fn matching_source(&self, id: &str, path: &Path, frame: &str) -> Option<&Source> {
        self.ticket.source.as_ref().filter(|source| {
            self.ticket.key.nonce() == Some(id)
                && source.transcript == path
                && self.frame_hash == hash(frame)
                && source.validate(&self.ticket.key).is_ok()
        })
    }
}

pub fn validate_prepared_frame(
    (provider, session, nonce): (&str, &str, &str),
    path: &Path,
    offset: u64,
    frame: &str,
) -> Result<(), String> {
    let c = context().ok_or("frame registration outside a channel attempt")?;
    let source = c.source()?;
    (c.matching_source(nonce, path, frame).is_some()
        && source.provider == provider
        && source.target["owner"] == session
        && offset >= source.offset)
        .then_some(())
        .ok_or_else(|| "adapter registration differs from prepared attempt".into())
}

pub fn matches_prepared_frame(id: &str, path: &Path, frame: &str) -> bool {
    context().is_some_and(|c| c.matching_source(id, path, frame).is_some())
}

pub fn matches_prepared_frame_at(id: &str, path: &Path, offset: u64, frame: &str) -> bool {
    context().is_some_and(|c| {
        c.matching_source(id, path, frame)
            .is_some_and(|source| offset >= source.offset)
    })
}

pub(super) fn scoped_observed(
    provider: &str,
    session: &str,
    prompts: &[String],
) -> Option<ObservedAttempt> {
    let c = context()?;
    let ours = c
        .ticket
        .source
        .as_ref()
        .is_some_and(|source| source.provider == provider && source.target["owner"] == session)
        && prompts
            .iter()
            .flat_map(|prompt| class_hashes(prompt))
            .any(|hash| hash == c.class_hash);
    Some(if ours {
        ObservedAttempt::Pending
    } else {
        ObservedAttempt::None
    })
}

fn owned(
    state: &Snapshot,
    include: impl Fn(&OwnedEntry<'_>) -> bool,
    mut on_materialize: impl FnMut(),
) -> impl Iterator<Item = Entry> {
    candidates(state)
        .filter(move |candidate| include(candidate))
        .map(move |candidate| materialize(candidate, &mut on_materialize))
}

fn candidates(state: &Snapshot) -> impl Iterator<Item = OwnedEntry<'_>> {
    let live = state.live.iter().map(|b| OwnedEntry::Bound(&b.entry));
    let planned = state.planned.iter().map(OwnedEntry::Unbound);
    let passive = state.passive.iter().filter_map(|p| {
        if p.state == collision::ABANDONED {
            return None;
        }
        match (&p.entry, &p.registration) {
            (Some(e), _) => Some(OwnedEntry::Bound(e)),
            (None, Some(r)) => Some(OwnedEntry::Unbound(r)),
            (None, None) => None,
        }
    });
    live.chain(planned).chain(passive)
}

#[derive(Clone, Copy)]
enum OwnedEntry<'a> {
    Bound(&'a Entry),
    Unbound(&'a Registration),
}

fn materialize(candidate: OwnedEntry<'_>, on_materialize: impl FnOnce()) -> Entry {
    on_materialize();
    let r = match candidate {
        OwnedEntry::Bound(entry) => return entry.clone(),
        OwnedEntry::Unbound(r) => r,
    };
    Entry {
        id: r.key.nonce().unwrap_or_default().into(),
        provider: r.key.provider().unwrap_or_default().into(),
        session: r.key.owner().unwrap_or_default().into(),
        path: PathBuf::new(),
        file: [0, 0],
        offset: 0,
        author: r.frame.author.clone(),
        hash: r.frame.hash.clone(),
        body_hash: r.frame.body_hash.clone(),
        class_hash: r.frame.class_hash.clone(),
        header: r.frame.header.clone(),
        screen_prefix: r.frame.screen_prefix.clone(),
        events: vec![],
        append: None,
    }
}

// Writer fixtures require Unix file identity and confirmed parent directory fsync.
#[cfg(unix)]
#[cfg(test)]
#[path = "v2/carried_tests.rs"]
mod carried_tests;
#[cfg(all(test, unix))]
#[path = "v2_compaction_tests.rs"]
mod compaction_tests;
#[cfg(test)]
mod keyless_platform_tests;
#[cfg(all(test, unix))]
#[path = "v2_tests.rs"]
mod tests;

pub fn scoped_source() -> Option<Result<Source, String>> {
    let c = context()?;
    Some(c.source().and_then(|source| {
        source.validate(&c.ticket.key)?;
        Ok(source.clone())
    }))
}

//! Queue-owned frame registrations; passive evidence never consumes a live slot.
use super::*;
use crate::services::process_boot::{Gauge, cache};
use serde_json::{Value, json};
use std::num::NonZeroU64;
use std::sync::{Arc, Mutex};

#[cfg(unix)]
pub mod carried;
#[cfg(unix)]
mod channel_views;
mod collision;
pub(super) mod keyless;
mod migration;
pub mod native;
pub mod native_delivery;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod native_support;
#[cfg(all(test, unix))]
pub(crate) mod native_tests;
mod read_stamp;
pub(super) mod reader;
mod retention;
mod slots;
use slots::Slots;

/// A 64-bit content digest; equal digests stand for equal bytes.
fn digest(bytes: &[u8]) -> u64 {
    let hash = blake3::hash(bytes);
    let mut head = [0; 8];
    head.copy_from_slice(&hash.as_bytes()[..8]);
    u64::from_le_bytes(head)
}

#[cfg(all(test, unix))]
mod digest_observation {
    pub(super) use super::read_stamp::tests::record_digest;
}

#[cfg(not(all(test, unix)))]
mod digest_observation {
    #[inline(always)]
    pub(super) fn record_digest(_: &blake3::Hasher) {}
}

fn encoded_digest(value: &impl Serialize) -> Result<u64, String> {
    let mut hasher = blake3::Hasher::new();
    serde_json::to_writer(&mut hasher, value).map_err(|e| e.to_string())?;
    digest_observation::record_digest(&hasher);
    let mut head = [0; 8];
    head.copy_from_slice(&hasher.finalize().as_bytes()[..8]);
    Ok(u64::from_le_bytes(head))
}

pub use crate::domain::human_input::native_source::Source;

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
            screen_prefix: screen::prefix(text),
        }
    }
    fn bind(&self, key: &Value, source: &Source) -> Entry {
        Entry {
            id: key["attempt"]["nonce"].as_str().unwrap_or_default().into(),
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
    key: Value,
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
    /// When a prune pass first saw the entry retired, in seconds since the epoch.
    retired_at: Option<u64>,
}
#[derive(Clone)]
struct Digested<T> {
    value: T,
    digest: Option<u64>,
    registered_at: Option<NonZeroU64>,
}
impl<T> From<T> for Digested<T> {
    fn from(value: T) -> Self {
        Self {
            value,
            digest: None,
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
        self.digest = None;
        &mut self.value
    }
}
impl Digested<Passive> {
    fn digest(&mut self) -> Result<u64, String> {
        if let Some(digest) = self.digest {
            return Ok(digest);
        }
        let digest = encoded_digest(self)?;
        self.digest = Some(digest);
        Ok(digest)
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
    fn write(&self, out: impl std::io::Write) -> std::io::Result<()> {
        let mut out = std::io::BufWriter::with_capacity(1 << 16, out);
        serde_json::to_writer(&mut out, self)?;
        std::io::Write::flush(&mut out)
    }
    fn digest(&self) -> Result<blake3::Hash, String> {
        let mut hasher = blake3::Hasher::new();
        self.write(&mut hasher).map_err(|e| e.to_string())?;
        digest_observation::record_digest(&hasher);
        Ok(hasher.finalize())
    }
    fn shape(&mut self) -> Result<u64, String> {
        let mut parts = vec![
            u64::from(self.version),
            encoded_digest(&self.live)?,
            encoded_digest(&self.planned)?,
        ];
        for at in 0..self.passive.len() {
            parts.push(self.passive.digest_at(at)?);
        }
        let bytes: Vec<u8> = parts.into_iter().flat_map(u64::to_le_bytes).collect();
        Ok(digest(&bytes))
    }
    fn locate(&self, namespace: &str, key: &Value) -> Option<(&Registration, Option<&Entry>)> {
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
    fn abandoned(&self, namespace: &str, key: &Value) -> bool {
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

/// What a transaction found under the ledger lock.
enum Ledger<'a> {
    /// A V1 store, which the V1 writer still changes in place.
    V1,
    V2(&'a mut Snapshot),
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
            capacity: CAPACITY,
        }
    }
    fn capacity(&self) -> usize {
        self.capacity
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
    fn transaction<T>(
        &self,
        apply: impl FnOnce(&mut Snapshot) -> Result<T, String>,
    ) -> Result<T, String> {
        self.transaction_checked(|_| Ok(()), apply)
    }
    #[track_caller]
    fn transaction_checked<T>(
        &self,
        check: impl FnOnce(&Snapshot) -> Result<(), String>,
        apply: impl FnOnce(&mut Snapshot) -> Result<T, String>,
    ) -> Result<T, String> {
        self.locked(false, check, |ledger| match ledger {
            Ledger::V2(state) => apply(state),
            Ledger::V1 => Err("a migrating transaction found a V1 store".into()),
        })
    }
    /// One transaction under the `cached` mutex and the `.lock` flock. A `keyless` writer gets a V1
    /// file as [`Ledger::V1`] instead of migrating, and V1's success without a directory fsync.
    #[track_caller]
    fn locked<T>(
        &self,
        keyless: bool,
        check: impl FnOnce(&Snapshot) -> Result<(), String>,
        apply: impl FnOnce(Ledger<'_>) -> Result<T, String>,
    ) -> Result<T, String> {
        use crate::services::discord::runtime_store::{
            AtomicWriteContext, durable_publish::FlushStatus,
        };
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
        let context = || AtomicWriteContext::new("injected_frames_v2");
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let present =
            self.refresh_transaction_cache(&mut cached, &mut pending, CANDIDATE_UNCONFIRMED)?;
        if keyless && present && cached.legacy() {
            cached.clear();
            return apply(Ledger::V1);
        }
        check(cached.state().ok_or("history cache unavailable")?)?;
        let state = cached.state_mut().ok_or("history cache unavailable")?;
        let pruned = self.prune_due(state);
        let applied = apply(Ledger::V2(state));
        let (result, shape) = match applied.and_then(|result| Ok((result, cached.changed()?))) {
            Ok(value) => value,
            Err(error) => {
                cached.clear();
                if pruned {
                    *self
                        .pruned
                        .lock()
                        .unwrap_or_else(|error| error.into_inner()) = None;
                }
                return Err(error);
            }
        };
        let Some(shape) = shape else {
            cached.measure();
            return Ok(result);
        };
        let published = cached.publish(&self.path, context());
        match published {
            Ok((FlushStatus::Flushed, candidate)) => {
                cached.published(candidate, shape)?;
                Ok(result)
            }
            // The V1 writer it replaces confirms a rename alone on Windows (no directory fsync).
            Ok((FlushStatus::UnflushedPlatform, candidate)) if keyless => {
                cached.published(candidate, shape)?;
                Ok(result)
            }
            status => {
                let old = cached.take_digest();
                if let Ok((_, candidate)) = status {
                    *pending = old.map(|old| (old, candidate));
                }
                Err(PUBLICATION_UNCONFIRMED.into())
            }
        }
    }
    pub fn prepare(&self, namespace: &str, input: &Value) -> Result<(), String> {
        let key = json!({"identity":input["identity"],"attempt":input["attempt"]});
        let frame = input["payload"]["frame"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("unprepared frame")?;
        let author = input["original"]["author_id"]
            .as_u64()
            .ok_or("missing author")?
            .to_string();
        let source = if let Some(source) = input.get("resolved_source").filter(|s| !s.is_null()) {
            Some(serde_json::from_value::<Source>(source.clone()).map_err(|e| e.to_string())?)
        } else if key["attempt"]["source"]["kind"] == "existing" {
            let s = &key["attempt"]["source"];
            Some(serde_json::from_value::<Source>(json!({"target":key["attempt"]["target"],
                "provider":key["attempt"]["provider"],"session_id":s["session_id"],
                "transcript":s["transcript"],"file":s["file"],"offset":s["offset"],"binding_watermark":null})).map_err(|e| e.to_string())?)
        } else {
            None
        };
        if let Some(source) = &source {
            source.validate(&key)?;
        }
        if namespace.is_empty()
            || key["attempt"]["nonce"].as_str().is_none_or(str::is_empty)
            || key["identity"]["sources"]
                .as_array()
                .is_none_or(Vec::is_empty)
        {
            return Err("missing full attempt identity".into());
        }
        let capacity = self.capacity();
        let bind = self.transaction(|state| {
            if let Some((registered, _)) = state.locate(namespace, &key) {
                if registered.frame.hash != hash(frame)
                    || registered
                        .source
                        .as_ref()
                        .zip(source.as_ref())
                        .is_some_and(|(a, b)| a != b)
                {
                    return Err("immutable history registration changed".into());
                }
                return Ok(registered.source.is_none() && source.is_some());
            }
            if state.live.len() + state.planned.len() >= capacity {
                return Err("active frame slots full".into());
            }
            let registration = Registration {
                namespace: namespace.into(),
                key: key.clone(),
                frame: Frame::new(&author, frame),
                source: source.clone(),
                native_settlement: None,
            };
            if let Some(source) = &registration.source {
                state.live.push(Bound {
                    entry: registration.frame.bind(&registration.key, source),
                    registration,
                });
            } else {
                state.planned.push(registration);
            }
            Ok(false)
        })?;
        if bind {
            self.bind(
                namespace,
                &key,
                source.as_ref().ok_or("missing resolved source")?,
            )?;
        }
        Ok(())
    }
    pub fn bind(&self, namespace: &str, key: &Value, source: &Source) -> Result<(), String> {
        source.validate(key)?;
        self.transaction(|state| {
            if let Some((registered, _)) = state.locate(namespace, key)
                && let Some(old) = &registered.source
            {
                return (old == source)
                    .then_some(())
                    .ok_or_else(|| "source already bound".into());
            }
            if let Some(at) = state.planned.find(namespace, key) {
                let mut registration = state.planned.remove(at);
                registration.source = Some(source.clone());
                if let Some(native) = &mut registration.native_settlement {
                    native.ticket.source = Some(source.clone());
                }
                state.live.push(Bound {
                    entry: registration.frame.bind(key, source),
                    registration,
                });
                return Ok(());
            }
            let at = (state.passive.find(namespace, key)).ok_or("attempt registration missing")?;
            let mut slot = state.passive.item_mut(at);
            let passive: &mut Passive = &mut slot;
            let registration = passive.registration.as_mut().ok_or("legacy registration")?;
            registration.source = Some(source.clone());
            if let Some(native) = &mut registration.native_settlement {
                native.ticket.source = Some(source.clone());
            }
            passive.entry = Some(registration.frame.bind(key, source));
            Ok(())
        })
    }
    pub fn project(&self, snapshot: &Value) -> Result<(), String> {
        let namespace = snapshot["namespace"]
            .as_str()
            .ok_or("missing queue namespace")?;
        self.transaction(|state| {
            let disposition = |r: &Registration| -> Option<&'static str> {
                if r.namespace != namespace {
                    return None;
                }
                let same = |input: &Value| {
                    input["identity"] == r.key["identity"] && input["attempt"] == r.key["attempt"]
                };
                if same(&snapshot["head_injection"]) {
                    return None;
                }
                if let Some(retained) = snapshot["retained_inputs"]
                    .as_array()
                    .and_then(|xs| xs.iter().find(|x| same(&x["input"])))
                {
                    // Only the queue's exact not-sent proof on a Reserved input frees the candidate.
                    let abandoned = retained["disposition"] == "known_not_sent"
                        && retained["input"]["phase"] == "reserved";
                    return Some(if abandoned {
                        collision::ABANDONED
                    } else {
                        "retained"
                    });
                }
                // A refusal for good proved no paste, so its candidate is free as well.
                if snapshot["refused_inputs"]
                    .as_array()
                    .is_some_and(|xs| xs.iter().any(|x| same(&x["input"])))
                {
                    return Some(collision::ABANDONED);
                }
                if snapshot["terminal_identities"]
                    .as_array()
                    .is_some_and(|xs| xs.iter().any(|x| x["identity"] == r.key["identity"]))
                {
                    return Some("settled");
                }
                Some("retained")
            };
            let mut live = Vec::new();
            for bound in state.live.drain(..) {
                if let Some(status) = disposition(&bound.registration) {
                    let mut passive = Passive {
                        registration: Some(bound.registration),
                        entry: Some(bound.entry),
                        state: status.into(),
                        retired_at: None,
                    };
                    passive.compact();
                    state.passive.push(passive.into());
                } else {
                    live.push(bound);
                }
            }
            state.live = live.into();
            let mut planned = Vec::new();
            for registration in state.planned.drain(..) {
                if let Some(status) = disposition(&registration) {
                    let mut passive = Passive {
                        registration: Some(registration),
                        entry: None,
                        state: status.into(),
                        retired_at: None,
                    };
                    passive.compact();
                    state.passive.push(passive.into());
                } else {
                    planned.push(registration);
                }
            }
            state.planned = planned.into();
            // Evidence only advances: retained to abandoned or settled, abandoned to settled.
            let rank = |state: &str| {
                ["retained", collision::ABANDONED, "settled"]
                    .iter()
                    .position(|s| *s == state)
            };
            let advanced: Vec<_> = (state.passive.iter().enumerate())
                .filter_map(|(at, passive)| {
                    let next = disposition(passive.registration.as_ref()?)?;
                    (rank(next) > rank(&passive.state)).then_some((at, next))
                })
                .collect();
            for (at, next) in advanced {
                let mut passive = state.passive.item_mut(at);
                passive.state = next.into();
                passive.compact();
            }
            Ok(())
        })
    }
    #[track_caller]
    fn inspect<T>(&self, apply: impl FnOnce(&Snapshot) -> Result<T, String>) -> Result<T, String> {
        self.inspect_cache(|cache| apply(cache.state().ok_or("history cache missing")?))
    }
    /// `apply` over the cache once it holds the file's current history, under the history lock.
    #[track_caller]
    fn inspect_cache<T>(
        &self,
        apply: impl FnOnce(&mut read_stamp::Cache) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut cache = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.path.with_extension("lock"))
            .map_err(|e| e.to_string())?;
        lock.lock().map_err(|e| e.to_string())?;
        cache.refresh(&self.path, std::time::SystemTime::now(), read_stamp::fstat)?;
        apply(&mut cache)
    }
    pub fn source(&self, namespace: &str, key: &Value) -> Result<Source, String> {
        self.inspect(|state| {
            state
                .locate(namespace, key)
                .and_then(|(r, _)| r.source.clone())
                .ok_or_else(|| "source not bound".into())
        })
    }
    pub fn registered(&self, namespace: &str, key: &Value, path: &Path, frame: &str) -> bool {
        self.inspect(|state| {
            Ok(state.locate(namespace, key).is_some_and(|(r, e)| {
                r.frame.hash == hash(frame)
                    && e.is_some_and(|e| {
                        e.path == path
                            && std::fs::metadata(path).is_ok_and(|m| file_id(&m) == e.file)
                    })
            }))
        })
        .unwrap_or(false)
    }
    pub fn receipt(
        &self,
        namespace: &str,
        key: &Value,
        (path, offset, kind, row, frame): (&Path, u64, &str, Option<&str>, &str),
    ) -> Option<bool> {
        let file = file_id(&std::fs::metadata(path).ok()?);
        self.transaction(|state| {
            let Some((registration, Some(entry))) = state.locate(namespace, key) else {
                return Ok(None);
            };
            if state.abandoned(namespace, key) {
                return Ok(None);
            }
            if entry.path != path
                || entry.file != file
                || entry.offset > offset
                || registration.frame.hash != hash(frame)
            {
                return Ok(None);
            }
            let event_key =
                row.map_or_else(|| format!("{kind}:{offset}"), |row| format!("{kind}:{row}"));
            let same = |e: &Entry| e.path == path && e.file == file;
            if let Some((owner, _)) = state
                .entries()
                .find(|(_, e)| same(e) && e.events.iter().any(|event| event.key == event_key))
            {
                return Ok(owner
                    .is_some_and(|r| r.namespace == namespace && r.key == *key)
                    .then_some(true));
            }
            let collision =
                collision::contested(state, (namespace, key, registration, entry), kind, offset);
            if collision {
                return Ok(None);
            }
            let event = Event {
                key: event_key,
                row: row.map(str::to_string),
                kind: kind.into(),
            };
            if let Some(at) = state.live.find(namespace, key) {
                state.live.item_mut(at).entry.events.push(event);
            } else if let Some(at) = state.passive.find(namespace, key) {
                (state.passive.item_mut(at))
                    .entry
                    .as_mut()
                    .ok_or("unbound passive")?
                    .events
                    .push(event);
            }
            Ok(Some(true))
        })
        .ok()
        .flatten()
    }
    pub fn json(&self) -> Result<Value, String> {
        self.inspect(|state| serde_json::to_value(state).map_err(|e| e.to_string()))
    }
}

#[derive(Clone)]
enum ScopedAttempt {
    Ledger(Registry),
    #[cfg(unix)]
    Channel {
        ticket: native::Ticket,
        frame_hash: String,
        class_hash: String,
    },
}

impl ScopedAttempt {
    fn ledger(&self) -> Option<&Registry> {
        match self {
            Self::Ledger(registry) => Some(registry),
            #[cfg(unix)]
            Self::Channel { .. } => None,
        }
    }
}

#[derive(Clone)]
struct Context {
    attempt: ScopedAttempt,
    namespace: String,
    key: Value,
    receipt_only: bool,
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
pub fn with_attempt<T>(
    registry: &Registry,
    namespace: &str,
    key: &Value,
    f: impl FnOnce() -> T,
) -> Result<T, String> {
    let source = registry.inspect(|state| {
        state
            .locate(namespace, key)
            .map(|(r, _)| r.source.clone())
            .ok_or_else(|| "unregistered attempt scope".into())
    })?;
    if let Some(source) = source {
        source.validate(key)?;
    }
    Ok(with_context(
        Context {
            attempt: ScopedAttempt::Ledger(registry.clone()),
            namespace: namespace.into(),
            key: key.clone(),
            receipt_only: false,
        },
        f,
    ))
}

#[cfg(unix)]
pub fn with_channel_attempt<T>(
    namespace: &str,
    ticket: &native::Ticket,
    frame: &str,
    f: impl FnOnce() -> T,
) -> Result<T, String> {
    Ok(with_context(
        Context {
            attempt: ScopedAttempt::Channel {
                ticket: ticket.clone(),
                frame_hash: hash(frame),
                class_hash: hash(frame.trim()),
            },
            namespace: namespace.into(),
            key: ticket.key.clone(),
            receipt_only: false,
        },
        f,
    ))
}

#[cfg(unix)]
pub fn scoped_channel_ticket() -> Result<(String, native::Ticket), String> {
    let context = context().ok_or("native attempt scope unavailable")?;
    if !context.receipt_only
        && let ScopedAttempt::Channel { ticket, .. } = context.attempt
    {
        return Ok((context.namespace, ticket));
    }
    Err("native channel attempt scope unavailable".into())
}

pub(super) fn scoped_register(
    args: (&str, &str, &str, &str),
    path: &Path,
    offset: u64,
    frame: &str,
) -> Option<Result<(), String>> {
    let c = context()?;
    if c.receipt_only {
        return Some(Err("a receipt scope registers nothing".into()));
    }
    let (provider, session, nonce, _) = args;
    let (registered, source) = match c.attempt {
        ScopedAttempt::Ledger(registry) => (
            registry.registered(&c.namespace, &c.key, path, frame),
            registry.source(&c.namespace, &c.key),
        ),
        #[cfg(unix)]
        ScopedAttempt::Channel {
            ticket, frame_hash, ..
        } => (
            frame_hash == hash(frame)
                && ticket
                    .source
                    .as_ref()
                    .is_some_and(|s| s.transcript == path && s.validate(&c.key).is_ok()),
            ticket
                .source
                .ok_or_else(|| "native attempt source unavailable".into()),
        ),
    };
    Some(source.and_then(|s| {
        (registered
            && c.key["attempt"]["nonce"] == nonce
            && s.provider == provider
            && s.target["owner"] == session
            && offset >= s.offset)
            .then_some(())
            .ok_or_else(|| "adapter registration differs from prepared attempt".into())
    }))
}
pub(super) fn scoped_registered(id: &str, path: &Path, frame: &str) -> Option<bool> {
    let c = context()?;
    Some(
        c.key["attempt"]["nonce"] == id
            && match c.attempt {
                ScopedAttempt::Ledger(registry) => {
                    registry.registered(&c.namespace, &c.key, path, frame)
                }
                #[cfg(unix)]
                ScopedAttempt::Channel {
                    ticket, frame_hash, ..
                } => {
                    frame_hash == hash(frame)
                        && ticket
                            .source
                            .is_some_and(|s| s.transcript == path && s.validate(&c.key).is_ok())
                }
            },
    )
}
pub(super) fn scoped_receipt(
    id: &str,
    path: &Path,
    offset: u64,
    kind: &str,
    row: Option<&str>,
    frame: &str,
) -> Option<Option<bool>> {
    let c = context()?;
    Some(match c.attempt {
        ScopedAttempt::Ledger(registry) => (c.key["attempt"]["nonce"] == id)
            .then(|| registry.receipt(&c.namespace, &c.key, (path, offset, kind, row, frame)))
            .flatten(),
        #[cfg(unix)]
        ScopedAttempt::Channel { .. } => None,
    })
}
pub(super) fn scoped_receipt_row(id: &str, path: &Path) -> Option<Option<String>> {
    let c = context()?;
    let Some(registry) = c.attempt.ledger() else {
        return Some(None);
    };
    Some(
        registry
            .inspect(|state| {
                Ok(state
                    .locate(&c.namespace, &c.key)
                    .and_then(|(_, e)| e)
                    .filter(|e| e.id == id && e.path == path)
                    .and_then(|e| e.events.iter().find_map(|event| event.row.clone())))
            })
            .ok()
            .flatten(),
    )
}
pub(super) fn scoped_observed(
    provider: &str,
    session: &str,
    prompts: &[String],
    row: Option<&str>,
) -> Option<ObservedAttempt> {
    let c = context()?;
    let Some(registry) = c.attempt.ledger() else {
        return Some(match c.attempt {
            #[cfg(unix)]
            ScopedAttempt::Channel {
                ticket:
                    native::Ticket {
                        source: Some(source),
                        ..
                    },
                class_hash,
                ..
            } if source.provider == provider
                && source.target["owner"] == session
                && prompts
                    .iter()
                    .flat_map(|p| class_hashes(p))
                    .any(|h| h == class_hash) =>
            {
                ObservedAttempt::Pending
            }
            _ => ObservedAttempt::None,
        });
    };
    Some(
        registry
            .inspect(|state| {
                let matching = (!state.abandoned(&c.namespace, &c.key))
                    .then(|| state.locate(&c.namespace, &c.key))
                    .flatten()
                    .and_then(|(_, e)| e)
                    .filter(|e| {
                        e.provider == provider
                            && e.session == session
                            && prompts
                                .iter()
                                .flat_map(|p| class_hashes(p))
                                .any(|hash| hash == e.class_hash)
                    });
                Ok(match matching {
                    Some(e)
                        if row.is_some_and(|row| {
                            e.events
                                .iter()
                                .any(|event| event.row.as_deref() == Some(row))
                        }) =>
                    {
                        ObservedAttempt::Known(e.id.clone())
                    }
                    Some(_) => ObservedAttempt::Pending,
                    None => ObservedAttempt::None,
                })
            })
            .unwrap_or(ObservedAttempt::Pending),
    )
}
pub(super) fn scoped() -> bool {
    context().is_some()
}

/// The exact attempt a diagnostic receipt thread records into: its registry, namespace and key,
/// and nothing that writes a pane (no writer lease, payload permit or content scope).
pub(crate) struct ReceiptContext(Context);
impl ReceiptContext {
    pub(crate) fn capture() -> Option<Self> {
        context().map(|c| {
            Self(Context {
                receipt_only: true,
                ..c
            })
        })
    }
    /// Runs `f` with this attempt's history scope on the calling thread; a registration under it
    /// is refused, so only the receipt of the already prepared frame is recorded.
    pub(crate) fn enter<T>(&self, f: impl FnOnce() -> T) -> T {
        let previous = CONTEXT.with(|slot| slot.replace(Some(self.0.clone())));
        let _scope = Scope(previous);
        f()
    }
}

/// Whether the file is the V2 writer's; a missing file is not.
pub(super) fn is_v2(path: &Path) -> Result<bool, String> {
    match compat::v2_prefix(path) {
        Ok(v2) => Ok(v2),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.to_string()),
    }
}

/// Live, unabandoned passive and stand-in unbound entries as one V1 list, each beside the passive
/// slot of a keyless entry (no registration), the only kind a non-scoped writer may change.
fn owned(
    state: &Snapshot,
    include: impl Fn(&OwnedEntry<'_>) -> bool,
    mut on_materialize: impl FnMut(),
) -> impl Iterator<Item = (Entry, Option<usize>)> {
    let live = (state.live.iter()).map(|b| (OwnedEntry::Bound(&b.entry), None));
    let planned = state.planned.iter().map(|r| (OwnedEntry::Unbound(r), None));
    let passive = state.passive.iter().enumerate().filter_map(|(at, p)| {
        if p.state == collision::ABANDONED {
            return None;
        }
        match (&p.entry, &p.registration) {
            (Some(e), r) => Some((OwnedEntry::Bound(e), r.is_none().then_some(at))),
            (None, Some(r)) => Some((OwnedEntry::Unbound(r), None)),
            (None, None) => None,
        }
    });
    live.chain(planned)
        .chain(passive)
        .filter(move |(candidate, _)| include(candidate))
        .map(move |(candidate, slot)| (materialize(candidate, &mut on_materialize), slot))
}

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
    let attempt = &r.key["attempt"];
    let owner = attempt["target"]["owner"].as_str().unwrap_or_default();
    Entry {
        id: attempt["nonce"].as_str().unwrap_or_default().into(),
        provider: attempt["provider"].as_str().unwrap_or_default().into(),
        session: owner.into(),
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
#[cfg(all(test, unix))]
#[path = "v2_compaction_tests.rs"]
mod compaction_tests;
#[cfg(all(test, unix))]
#[path = "v2_tests.rs"]
mod tests;

pub fn scoped_source() -> Option<Result<Source, String>> {
    let c = context()?;
    let source = match c.attempt {
        ScopedAttempt::Ledger(registry) => registry.source(&c.namespace, &c.key),
        #[cfg(unix)]
        ScopedAttempt::Channel { ticket, .. } => ticket
            .source
            .ok_or_else(|| "native attempt source unavailable".into()),
    };
    Some(source.and_then(|source| {
        source.validate(&c.key)?;
        Ok(source)
    }))
}

//! The prepared attempt a frame is pasted under, and the evidence types its settlement keeps.
use super::*;
use serde_json::{Value, json};

pub mod native;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod native_support;
#[cfg(all(test, unix))]
mod native_tests;
pub mod transcript_evidence;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use native_support::Registry;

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
#[derive(Clone)]
struct Context {
    ticket: Box<native::Ticket>,
    frame_hash: String,
    class_hash: String,
    namespace: String,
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
    f: impl FnOnce() -> T,
) -> Result<T, String> {
    Ok(with_context(
        Context {
            ticket: Box::new(ticket.clone()),
            frame_hash: hash(frame),
            class_hash: hash(frame.trim()),
            namespace: namespace.into(),
        },
        f,
    ))
}

#[cfg(unix)]
pub fn scoped_channel_ticket() -> Result<(String, native::Ticket), String> {
    let context = context().ok_or("native attempt scope unavailable")?;
    Ok((context.namespace, *context.ticket))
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

pub fn scoped_source() -> Option<Result<Source, String>> {
    let c = context()?;
    Some(c.source().and_then(|source| {
        source.validate(&c.ticket.key)?;
        Ok(source.clone())
    }))
}

#[cfg(any(test, feature = "test-support"))]
pub fn in_attempt<T>(
    (provider, session, nonce, _): (&str, &str, &str, &str),
    transcript: &Path,
    offset: u64,
    frame: &str,
    run: impl FnOnce() -> T,
) -> T {
    let target =
        json!({"host": "herdr", "owner": session, "root": "/tmp", "execution_nonce": "run"});
    let file = file_id(&stat::path(transcript).unwrap());
    let key = Key::from(json!({
        "identity": {"primary": 1, "sources": [{"message_id": 1}]},
        "attempt": {"nonce": nonce, "provider": provider, "target": target, "source": {
            "kind": "existing", "session_id": "native", "transcript": transcript,
            "file": file, "offset": offset,
        }},
    }));
    let source = Source {
        target,
        provider: provider.into(),
        session_id: "native".into(),
        transcript: transcript.into(),
        file,
        offset,
        binding_watermark: None,
    };
    let context = Context {
        ticket: Box::new(native::Ticket {
            key,
            channel_id: 1,
            source: Some(source),
            owning_episode: None,
            extra: Default::default(),
        }),
        frame_hash: hash(frame),
        class_hash: hash(frame.trim()),
        namespace: format!("{provider}/test"),
    };
    with_context(context, run)
}

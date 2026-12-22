use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::super::{
    claude_tui::host_input::{InputRefusal, MutationGate},
    provider::CancelToken,
    session_host::{HostKey, SubmitPayload},
};
use std::process::Output;
pub(crate) fn exit(code: i32, stderr: &str) -> Output {
    #[cfg(unix)]
    let status = std::os::unix::process::ExitStatusExt::from_raw(code << 8);
    #[cfg(windows)]
    let status = std::os::windows::process::ExitStatusExt::from_raw(code as u32);
    Output {
        status,
        stdout: Vec::new(),
        stderr: stderr.as_bytes().to_vec(),
    }
}

use crate::services::session_host::tmux_key_name;

pub struct SpyState {
    pub calls: Vec<String>,
    pub fail_send: Option<(usize, Result<Output, String>)>,
    pub cancel_after_send: Option<(usize, Arc<CancelToken>)>,
    pub refuse_after: Option<(usize, InputRefusal)>,
    pub captures: VecDeque<Option<String>>,
    pub buffers: Vec<String>,
    pub dead: bool,
    pub dead_after_send: Option<usize>,
    pub pane_size: Option<(usize, usize)>,
    pub pane_size_after_send: Option<Option<(usize, usize)>>,
    pub cancel_after_size: Option<Arc<CancelToken>>,
    pub sends: usize,
    pub assert_composer_lock: Option<String>,
    pub captures_after_send: Option<VecDeque<Option<String>>>,
    pub absent: bool,
    pub cancel_on: Option<(&'static str, usize, std::sync::Arc<CancelToken>)>,
    pub on_send: Option<SendHook>,
    pub on_alive: Option<SendHook>,
    pub on_enter: Option<Box<dyn FnMut()>>,
}

impl Default for SpyState {
    fn default() -> Self {
        Self {
            calls: Vec::new(),
            fail_send: None,
            cancel_after_send: None,
            refuse_after: None,
            captures: VecDeque::new(),
            buffers: Vec::new(),
            dead: false,
            dead_after_send: None,
            pane_size: Some((80, 24)),
            pane_size_after_send: None,
            cancel_after_size: None,
            sends: 0,
            assert_composer_lock: None,
            captures_after_send: None,
            absent: false,
            cancel_on: None,
            on_send: None,
            on_alive: None,
            on_enter: None,
        }
    }
}

pub(crate) type SendHook = Box<dyn FnMut(&str)>;

impl SpyState {
    fn capture(&mut self) -> Option<String> {
        if self.sends > 0
            && let Some(after) = &mut self.captures_after_send
        {
            return after.pop_front().flatten();
        }
        self.captures.pop_front().flatten()
    }

    fn record(&mut self, call: String) {
        self.calls.push(call);
        if let Some((prefix, nth, token)) = &self.cancel_on
            && self.calls.iter().filter(|c| c.starts_with(prefix)).count() == *nth
            && self.calls.last().is_some_and(|c| c.starts_with(prefix))
        {
            token
                .cancelled
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

fn without_escapes(capture: &str) -> String {
    let (mut out, mut chars) = (String::new(), capture.chars());
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
        } else if chars.next() == Some('[') {
            chars.by_ref().find(|c| ('\x40'..='\x7e').contains(c));
        }
    }
    out
}

impl Spy {
    pub(crate) fn capture(&mut self) -> Option<String> {
        let mut state = self.0.borrow_mut();
        state.record("capture".to_string());
        state.capture().map(|c| without_escapes(&c))
    }

    pub(crate) fn session_alive(&mut self, session: &str) -> bool {
        let mut state = self.0.borrow_mut();
        state.record("alive".to_string());
        if let Some(hook) = state.on_alive.as_mut() {
            hook(session);
        }
        !state.dead
    }

    pub(crate) fn present(&mut self) -> bool {
        let mut state = self.0.borrow_mut();
        state.record("present".to_string());
        !state.absent
    }

    #[cfg(unix)]
    pub(crate) fn retire(&mut self, reason_code: &str, reason: &str) {
        self.0
            .borrow_mut()
            .record(format!("retire:{reason_code}:{reason}"));
    }
}

#[derive(Clone)]
pub(crate) struct Spy(Rc<RefCell<SpyState>>);

impl Spy {
    fn assert_lock(&self) {
        if let Some(session) = self.0.borrow().assert_composer_lock.as_deref() {
            std::thread::scope(|scope| {
                assert!(
                    scope
                        .spawn(|| {
                            crate::services::codex_tui::input::try_with_composer_mutation_lock(
                                session,
                                || (),
                            )
                        })
                        .join()
                        .unwrap()
                        .is_none(),
                    "competing writer entered during submission"
                );
            });
        }
    }

    fn send(&mut self, call: String) -> Result<Output, String> {
        self.assert_lock();
        let mut state = self.0.borrow_mut();
        if let Some(hook) = state.on_send.as_mut() {
            hook(&call);
        }
        state.record(call);
        let index = state.sends;
        state.sends += 1;
        if let Some((at, token)) = &state.cancel_after_send
            && *at == index
        {
            token.cancelled.store(true, Ordering::Relaxed);
        }
        match state.fail_send.take() {
            Some((at, answer)) if at == index => answer,
            other => {
                state.fail_send = other;
                Ok(exit(0, ""))
            }
        }
    }

    pub(crate) fn read(&mut self, call: &str) -> Option<String> {
        self.assert_lock();
        let mut state = self.0.borrow_mut();
        state.calls.push(call.to_string());
        state.captures.pop_front().flatten()
    }

    pub(crate) fn record(&mut self, call: &str) -> std::cell::RefMut<'_, SpyState> {
        self.assert_lock();
        let mut state = self.0.borrow_mut();
        state.calls.push(call.to_string());
        state
    }
}

type Slot = std::thread::LocalKey<RefCell<Option<Spy>>>;
impl Spy {
    pub(crate) fn pane_alive(&mut self) -> bool {
        let state = self.record("alive");
        !state.dead && state.dead_after_send.is_none_or(|at| state.sends <= at)
    }

    pub(crate) fn pane_size(&mut self) -> Option<(usize, usize)> {
        let state = self.record("pane_size");
        if let Some(token) = &state.cancel_after_size {
            token.cancelled.store(true, Ordering::Relaxed);
        }
        match state.pane_size_after_send {
            Some(after) if state.sends > 0 => after,
            _ => state.pane_size,
        }
    }
}

impl MutationGate for Spy {
    fn admit(&self, _: &str) -> Result<(), InputRefusal> {
        match &mut self.0.borrow_mut().refuse_after {
            Some((0, refusal)) => Err(*refusal),
            Some((left, _)) => {
                *left -= 1;
                Ok(())
            }
            None => Ok(()),
        }
    }
}

pub struct SpyGuard<const CODEX: bool>(pub Rc<RefCell<SpyState>>);
thread_local! {
    static CLAUDE_SLOT: RefCell<Option<Spy>> = const { RefCell::new(None) };
    static CODEX_SLOT: RefCell<Option<Spy>> = const { RefCell::new(None) };
}
impl<const CODEX: bool> SpyGuard<CODEX> {
    pub(crate) fn with<R>(op: impl FnOnce(&mut Spy) -> R) -> Option<R> {
        let mut spy = Self::slot().with(|slot| slot.borrow_mut().take())?;
        let result = op(&mut spy);
        Self::slot().with(|slot| *slot.borrow_mut() = Some(spy));
        Some(result)
    }

    pub(crate) fn submit(payload: SubmitPayload<'_>) -> Result<Output, String> {
        Self::with(|spy| match payload {
            SubmitPayload::Literal(text) => spy.send(format!("literal:{text}")),
            SubmitPayload::LoadText { buffer, text } => {
                spy.0.borrow_mut().buffers.push(buffer.to_string());
                spy.send(format!("load:{text}"))
            }
            SubmitPayload::Paste { buffer, delete } => {
                spy.0.borrow_mut().buffers.push(buffer.to_string());
                spy.send(format!("paste:delete={delete}"))
            }
            SubmitPayload::Keys(keys) => {
                let names: Vec<_> = keys.iter().map(|key| tmux_key_name(*key)).collect();
                let result = spy.send(format!("keys:{}", names.join("+")));
                if keys == [HostKey::Enter] {
                    let action = spy.0.borrow_mut().on_enter.take();
                    if let Some(mut action) = action {
                        action();
                        spy.0.borrow_mut().on_enter = Some(action);
                    }
                }
                result
            }
            _ => panic!("unexpected input"),
        })
        .expect("installed spy")
    }

    pub(crate) fn slot() -> &'static Slot {
        if CODEX { &CODEX_SLOT } else { &CLAUDE_SLOT }
    }
    pub fn install(state: SpyState) -> Self {
        let state = Rc::new(RefCell::new(state));
        Self::slot().with(|slot| *slot.borrow_mut() = Some(Spy(state.clone())));
        Self(state)
    }
    pub fn calls(&self) -> Vec<String> {
        self.0.borrow().calls.clone()
    }
}
impl<const CODEX: bool> Drop for SpyGuard<CODEX> {
    fn drop(&mut self) {
        Self::slot().with(|slot| slot.borrow_mut().take());
    }
}

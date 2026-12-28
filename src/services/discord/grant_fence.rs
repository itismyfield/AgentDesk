use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ShutdownChange {
    Begin,
    Rollback,
    Terminal,
}

#[derive(Default)]
pub struct GrantGate {
    terminal: Mutex<bool>,
    stopped: AtomicBool,
    changes: watch::Sender<()>,
}

impl GrantGate {
    pub fn publish(&self, change: ShutdownChange, store: impl FnOnce()) {
        let mut terminal = self.terminal.lock().unwrap_or_else(|e| e.into_inner());
        if *terminal && change == ShutdownChange::Rollback {
            return;
        }
        *terminal |= change == ShutdownChange::Terminal;
        store();
        self.changes.send_replace(());
    }

    pub fn set_stopped(&self, stopped: bool) -> bool {
        let _publishing = self.terminal.lock().unwrap_or_else(|e| e.into_inner());
        let changed = self.stopped.swap(stopped, Ordering::SeqCst) != stopped;
        if changed {
            self.changes.send_replace(());
        }
        changed
    }

    pub fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    pub(in crate::services::discord) fn lock_grants(&self) -> impl Drop + '_ {
        self.terminal.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn unless_stopped<T>(&self, f: impl FnOnce() -> T) -> Option<T> {
        let _publishing = self.lock_grants();
        (!self.stopped()).then(f)
    }
}

#[derive(Clone)]
pub struct GrantFence {
    shutting_down: Arc<AtomicBool>,
    gate: Arc<GrantGate>,
}

impl GrantFence {
    pub fn new(shutting_down: Arc<AtomicBool>, gate: Arc<GrantGate>) -> Self {
        Self {
            shutting_down,
            gate,
        }
    }

    pub fn closed(&self) -> bool {
        self.stopped() || self.shutting_down.load(Ordering::SeqCst)
    }

    pub fn stopped(&self) -> bool {
        self.gate.stopped()
    }

    pub fn while_running<T>(&self, f: impl FnOnce() -> T) -> Option<T> {
        let terminal = self.gate.terminal.lock().unwrap_or_else(|e| e.into_inner());
        (!*terminal && !self.closed()).then(f)
    }

    pub fn changes(&self) -> watch::Receiver<()> {
        self.gate.changes.subscribe()
    }
}

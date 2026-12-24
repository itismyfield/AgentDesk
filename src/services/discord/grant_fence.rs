use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ShutdownChange {
    Begin,
    Rollback,
    Terminal,
}

pub struct GrantGate {
    terminal: Mutex<bool>,
    changes: watch::Sender<()>,
}

impl Default for GrantGate {
    fn default() -> Self {
        Self {
            terminal: Mutex::new(false),
            changes: watch::channel(()).0,
        }
    }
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
        self.shutting_down.load(Ordering::SeqCst)
    }

    pub fn while_running<T>(&self, f: impl FnOnce() -> T) -> Option<T> {
        let terminal = self.gate.terminal.lock().unwrap_or_else(|e| e.into_inner());
        (!*terminal && !self.closed()).then(f)
    }

    pub fn changes(&self) -> watch::Receiver<()> {
        self.gate.changes.subscribe()
    }
}

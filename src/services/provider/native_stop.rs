use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

#[derive(Default)]
pub struct State {
    admission: Mutex<()>,
    first_key: Arc<FirstKeyGate>,
}

#[derive(Default)]
pub struct FirstKeyGate(AtomicU8);

const UNGATED: u8 = 0;
const NO_KEY_YET: u8 = 1;
const STOPPED_BEFORE_KEY: u8 = 2;
const MAY_HAVE_WRITTEN: u8 = 3;

impl FirstKeyGate {
    pub fn arm(&self) {
        let _ = self.gate(UNGATED, NO_KEY_YET);
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn write_for_test(&self) -> bool {
        self.write()
    }

    pub(crate) fn write(&self) -> bool {
        self.gate(NO_KEY_YET, MAY_HAVE_WRITTEN)
            .is_none_or(|current| current != STOPPED_BEFORE_KEY)
    }
    fn gate(&self, from: u8, to: u8) -> Option<u8> {
        (self.0)
            .compare_exchange(from, to, Ordering::AcqRel, Ordering::Acquire)
            .err()
    }
    pub fn stopped_before_key(&self) -> bool {
        self.0.load(Ordering::Acquire) == STOPPED_BEFORE_KEY
    }
    pub fn may_have_written(&self) -> bool {
        self.0.load(Ordering::Acquire) == MAY_HAVE_WRITTEN
    }
}

impl State {
    pub fn first_key(&self) -> Arc<FirstKeyGate> {
        self.first_key.clone()
    }

    pub(crate) fn admit(&self) -> MutexGuard<'_, ()> {
        let admission = self.admission.lock().unwrap_or_else(|e| e.into_inner());
        let _ = self.first_key.gate(NO_KEY_YET, STOPPED_BEFORE_KEY);
        admission
    }
}

use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LeaseEpoch(NonZeroU64);

impl LeaseEpoch {
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let epoch = NEXT
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |epoch| {
                epoch.checked_add(1)
            })
            .expect("lease epoch exhausted");
        Self(NonZeroU64::new(epoch).expect("lease epochs start at one"))
    }

    pub fn get(self) -> u64 {
        self.0.get()
    }
}

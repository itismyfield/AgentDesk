use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeaseToken(u64);

#[derive(Default)]
pub struct DeliveryLeaseCell(Mutex<Option<(LeaseToken, Instant)>>);

impl DeliveryLeaseCell {
    pub fn acquire(&self, ttl: Duration) -> Option<LeaseToken> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut lease = self.lock();
        let now = Instant::now();
        if lease.is_some_and(|(_, deadline)| now < deadline) {
            return None;
        }
        let token = LeaseToken(NEXT.fetch_add(1, Ordering::Relaxed));
        *lease = Some((token, now + ttl));
        Some(token)
    }

    pub fn release(&self, token: LeaseToken) {
        let mut lease = self.lock();
        if lease.is_some_and(|(held, _)| held == token) {
            *lease = None;
        }
    }

    pub fn is_held(&self) -> bool {
        self.lock()
            .is_some_and(|(_, deadline)| Instant::now() < deadline)
    }

    fn lock(&self) -> MutexGuard<'_, Option<(LeaseToken, Instant)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
#[path = "lease/tests"]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(600);

    #[test]
    fn a_held_lease_admits_no_one_until_its_holder_releases_it() {
        let cell = DeliveryLeaseCell::default();
        let first = cell.acquire(LONG).unwrap();
        assert!(cell.is_held());
        assert!(cell.acquire(LONG).is_none());
        cell.release(first);
        assert!(!cell.is_held());
        assert!(cell.acquire(LONG).is_some());
    }

    #[test]
    fn an_expired_lease_is_free_and_its_late_release_keeps_the_successor() {
        let cell = DeliveryLeaseCell::default();
        let expired = cell.acquire(Duration::ZERO).unwrap();
        assert!(!cell.is_held());
        let successor = cell.acquire(LONG).unwrap();
        assert_ne!(expired, successor);
        cell.release(expired);
        assert!(cell.is_held());
        cell.release(successor);
        assert!(!cell.is_held());
    }
}

#[cfg(test)]
#[path = "lease/relay_state_contract_refs"]
mod relay_state_contract_refs {
    #[test]
    fn contract_symbols_exist() {
        let _ = super::DeliveryLeaseCell::acquire;
        let _ = super::DeliveryLeaseCell::release;
    }
}

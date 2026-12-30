use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_o::store::spool::source_key;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

#[derive(Default)]
struct Scope {
    nonce: Option<String>,
    keys: HashSet<String>,
}

#[derive(Clone, Default)]
pub struct Suspension(Arc<Mutex<Scope>>);

impl std::fmt::Debug for Suspension {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("Suspension")
            .field("count", &self.scope().keys.len())
            .finish_non_exhaustive()
    }
}

impl Suspension {
    fn scope(&self) -> std::sync::MutexGuard<'_, Scope> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn contains(&self, source: &SourceId) -> bool {
        self.scope().keys.contains(&source_key(source))
    }

    pub fn is_empty(&self) -> bool {
        self.scope().keys.is_empty()
    }

    pub fn nonce(&self) -> Option<String> {
        self.scope().nonce.clone()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn extend(&self, nonce: String, sources: impl IntoIterator<Item = SourceId>) {
        let mut scope = self.scope();
        scope
            .keys
            .extend(sources.into_iter().map(|source| source_key(&source)));
        scope.nonce = Some(nonce);
    }
}

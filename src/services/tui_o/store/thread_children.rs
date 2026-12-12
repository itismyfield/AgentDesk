//! Child init ordering, prepared behind the compiled capability until complete activation.

use super::{InitOrigin, Initialized, OStore, StoreError, durable};
use crate::services::session_host::surface_policy::InitScope;
use crate::services::session_host::surface_policy::VerifiedSurface;

mod child_store;
mod lifecycle;
pub use child_store::ChildStore;
pub(crate) use lifecycle::ChildLifecycle;

const FLOOR: &str = "thread_children.floor";

impl OStore {
    pub(super) fn init_channel_checked(
        &self,
        init: &Initialized,
        origin: InitOrigin,
        scope: &InitScope,
        verified: Option<&VerifiedSurface>,
        enabled: bool,
    ) -> Result<(), StoreError> {
        let outside = !scope.configured(init.channel);
        let reject = |why: &str| StoreError::Rejected(why.into());
        if outside {
            let parent = init
                .policy_parent
                .ok_or_else(|| reject("unconfigured channel requires policy_parent"))?;
            if !enabled
                || !verified.is_some_and(|surface| {
                    surface.matches(init.channel, parent, scope.kind(parent))
                })
            {
                return Err(reject(
                    "child output requires verified surface and complete activation",
                ));
            }
            durable::ensure_schema_one_floor(&self.root.join(FLOOR), "child floor")?;
        } else if init.policy_parent.is_some() {
            return Err(reject(
                "policy_parent requires an unconfigured verified child",
            ));
        }
        self.publish_init(init, origin)
    }
}

// Test seam for the child init tests mounted in the root test host.
#[cfg(any(test, feature = "test-support"))]
impl OStore {
    pub fn init_channel_checked_for_test(
        &self,
        init: &Initialized,
        origin: InitOrigin,
        scope: &InitScope,
        verified: Option<&VerifiedSurface>,
        enabled: bool,
    ) -> Result<(), StoreError> {
        self.init_channel_checked(init, origin, scope, verified, enabled)
    }
}

#[cfg(test)]
mod retirement_tests;

#[cfg(any(test, feature = "test-support"))]
impl OStore {
    fn fixture_scope(channels: &[u64]) -> std::sync::Arc<InitScope> {
        std::sync::Arc::new(InitScope::fixture(channels))
    }

    pub fn init_fixture_channel(&self, init: &Initialized) -> Result<(), StoreError> {
        self.init_channel(init, &Self::fixture_scope(&[init.channel]))
    }

    pub fn init_fixture_channel_as(
        &self,
        init: &Initialized,
        origin: InitOrigin,
    ) -> Result<(), StoreError> {
        self.init_channel_as(init, origin, &Self::fixture_scope(&[init.channel]))
    }

    pub fn begin_fixture_era_as(
        &self,
        init: &Initialized,
        origin: InitOrigin,
    ) -> Result<(), StoreError> {
        self.begin_era_as(init, origin, &Self::fixture_scope(&[init.channel]), None)
    }

    pub fn begin_fixture_era(
        &self,
        channels: &[u64],
        at: chrono::DateTime<chrono::Utc>,
        init_for: impl FnMut(u64) -> Result<Initialized, StoreError>,
    ) -> Result<super::OEra, StoreError> {
        self.begin_era(channels, at, &Self::fixture_scope(channels), init_for)
    }
}

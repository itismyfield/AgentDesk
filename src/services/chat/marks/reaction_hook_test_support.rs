use std::sync::Arc;

use super::{ResolvedIdentity, TurnViewReconciler, TurnViewTarget};
use crate::domain::outbound::OutboundDelivery;

pub(super) enum Route {
    Record(Arc<dyn OutboundDelivery>),
    Http(Arc<dyn OutboundDelivery>),
}

impl Route {
    pub(super) fn outbound(&self) -> Arc<dyn OutboundDelivery> {
        match self {
            Self::Record(client) | Self::Http(client) => client.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestReactionOp {
    pub target: TurnViewTarget,
    pub emoji: char,
    pub add: bool,
    pub(in crate::services::chat) identity: String,
}

impl TurnViewReconciler {
    pub fn record_test_reactions(&self, client: Arc<dyn OutboundDelivery>) {
        assert!(self.test_reaction_route.set(Route::Record(client)).is_ok());
    }

    pub fn use_test_reaction_http(&self, client: Arc<dyn OutboundDelivery>) {
        assert!(self.test_reaction_route.set(Route::Http(client)).is_ok());
    }

    #[cfg(unix)]
    pub async fn note_early_for_tests(
        &self,
        shared: &super::SharedData,
        target: TurnViewTarget,
    ) -> bool {
        self.note_accept_pending(shared, target, "test").await
    }

    #[cfg(unix)]
    pub fn early_persisted_for_tests(
        &self,
        shared: &super::SharedData,
        target: TurnViewTarget,
    ) -> bool {
        self.persisted_accept_pending(shared, Some(target.channel_id))
            .contains(&target)
    }

    pub fn ops(&self) -> Vec<TestReactionOp> {
        self.ops.lock().expect("turn view test op lock").clone()
    }

    pub(super) fn record_reaction_op(
        &self,
        target: TurnViewTarget,
        emoji: char,
        add: bool,
        identity: &ResolvedIdentity,
    ) {
        self.ops
            .lock()
            .expect("turn view test op lock")
            .push(TestReactionOp {
                target,
                emoji,
                add,
                identity: identity.label.clone(),
            });
    }
}

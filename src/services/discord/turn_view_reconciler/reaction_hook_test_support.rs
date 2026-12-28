use std::sync::Arc;

use super::{ResolvedIdentity, TurnViewReconciler, TurnViewTarget};
use crate::domain::outbound::OutboundDelivery;
use crate::services::discord::outbound::SerenityOutboundClient;
use poise::serenity_prelude as serenity;

pub(super) enum Route {
    Record(Arc<serenity::Http>),
    Http(Arc<serenity::Http>),
}

pub(super) fn test_outbound(http: &Arc<serenity::Http>) -> Arc<dyn OutboundDelivery> {
    Arc::new(SerenityOutboundClient::new(http.clone(), Arc::default()))
}

impl Route {
    pub(super) fn http(&self) -> &Arc<serenity::Http> {
        match self {
            Self::Record(http) | Self::Http(http) => http,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestReactionOp {
    pub target: TurnViewTarget,
    pub emoji: char,
    pub add: bool,
    pub(in crate::services::discord) identity: String,
}

impl TurnViewReconciler {
    pub fn record_test_reactions(&self, http: Arc<serenity::Http>) {
        assert!(self.test_reaction_route.set(Route::Record(http)).is_ok());
    }

    pub fn use_test_reaction_http(&self, http: Arc<serenity::Http>) {
        assert!(self.test_reaction_route.set(Route::Http(http)).is_ok());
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

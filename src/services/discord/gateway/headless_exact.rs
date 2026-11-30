//! Headless execution policy keeps its exact retry while delivery can use a bound channel.
use super::*;
use crate::services::discord::replay_policy::{ExactHandoff, ExactRetry};

type Restart = dyn Fn(ChannelId, ExactRetry) -> GatewayFuture<'static, ExactHandoff> + Send + Sync;

#[cfg(all(unix, any(test, feature = "test-support")))]
type PresentationHook = Box<dyn FnOnce() + Send>;
#[cfg(all(unix, any(test, feature = "test-support")))]
static BEFORE_PRESENTATION: std::sync::Mutex<Option<PresentationHook>> =
    std::sync::Mutex::new(None);

#[cfg(all(unix, any(test, feature = "test-support")))]
struct PresentationHookGuard;
#[cfg(all(unix, any(test, feature = "test-support")))]
impl Drop for PresentationHookGuard {
    fn drop(&mut self) {
        drop(
            BEFORE_PRESENTATION
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take(),
        );
    }
}

pub(in crate::services::discord) struct HeadlessExactGateway {
    base: HeadlessGateway,
    restart: Option<Arc<Restart>>,
    presentation: Option<Arc<dyn TurnGateway>>,
}

impl HeadlessExactGateway {
    pub(in crate::services::discord) fn new(
        restart: impl Fn(ChannelId, ExactRetry) -> GatewayFuture<'static, ExactHandoff>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self {
            base: HeadlessGateway,
            restart: Some(Arc::new(restart)),
            presentation: None,
        }
    }
    pub(in crate::services::discord) fn with_presentation(
        exact: Option<Self>,
        presentation: Arc<dyn TurnGateway>,
    ) -> Self {
        let mut gateway = exact.unwrap_or(Self {
            base: HeadlessGateway,
            restart: None,
            presentation: None,
        });
        gateway.presentation = Some(presentation);
        gateway
    }

    #[cfg(all(unix, any(test, feature = "test-support")))]
    pub(in crate::services::discord) fn before_next_presentation(
        hook: PresentationHook,
    ) -> impl Drop {
        *BEFORE_PRESENTATION
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(hook);
        PresentationHookGuard
    }

    fn presentation(&self) -> &dyn TurnGateway {
        self.presentation.as_deref().unwrap_or(&self.base)
    }
}

impl TurnGateway for HeadlessExactGateway {
    fn send_message<'a>(
        &'a self,
        channel: ChannelId,
        content: &'a str,
    ) -> GatewayFuture<'a, Result<MessageId, String>> {
        TurnGateway::send_message(self.presentation(), channel, content)
    }
    fn edit_message<'a>(
        &'a self,
        channel: ChannelId,
        message: MessageId,
        content: &'a str,
    ) -> GatewayFuture<'a, Result<(), String>> {
        TurnGateway::edit_message(self.presentation(), channel, message, content)
    }
    fn delete_message<'a>(
        &'a self,
        channel: ChannelId,
        message: MessageId,
    ) -> GatewayFuture<'a, Result<(), String>> {
        self.presentation().delete_message(channel, message)
    }
    fn send_long_message_with_rollback<'a>(
        &'a self,
        channel: ChannelId,
        anchor: MessageId,
        content: &'a str,
    ) -> GatewayFuture<'a, Result<Vec<MessageId>, String>> {
        self.presentation()
            .send_long_message_with_rollback(channel, anchor, content)
    }
    fn replace_message_with_outcome<'a>(
        &'a self,
        channel: ChannelId,
        message: MessageId,
        content: &'a str,
    ) -> GatewayFuture<'a, Result<ReplaceLongMessageOutcome, String>> {
        self.presentation()
            .replace_message_with_outcome(channel, message, content)
    }
    fn schedule_retry_with_history<'a>(
        &'a self,
        channel: ChannelId,
        message: MessageId,
        text: &'a str,
    ) -> GatewayFuture<'a, ()> {
        self.base
            .schedule_retry_with_history(channel, message, text)
    }
    fn schedule_exact_retry_with_history<'a>(
        &'a self,
        channel: ChannelId,
        retry: ExactRetry,
    ) -> GatewayFuture<'a, ExactHandoff> {
        match &self.restart {
            Some(restart) => restart(channel, retry),
            None => self.base.schedule_exact_retry_with_history(channel, retry),
        }
    }
    fn dispatch_queued_turn<'a>(
        &'a self,
        channel: ChannelId,
        intervention: &'a Intervention,
        owner: &'a str,
        more: bool,
        lease: Option<Arc<crate::services::turn_orchestrator::DispatchLease>>,
    ) -> GatewayFuture<'a, Result<(), String>> {
        self.base
            .dispatch_queued_turn(channel, intervention, owner, more, lease)
    }
    fn validate_live_routing<'a>(
        &'a self,
        channel: ChannelId,
    ) -> GatewayFuture<'a, Result<(), String>> {
        self.base.validate_live_routing(channel)
    }
    fn requester_mention(&self) -> Option<String> {
        self.base.requester_mention()
    }
    fn can_chain_locally(&self) -> bool {
        self.base.can_chain_locally()
    }
    fn can_deliver_directly(&self) -> bool {
        #[cfg(all(unix, any(test, feature = "test-support")))]
        if self.presentation.is_some() {
            let hook = BEFORE_PRESENTATION
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .take();
            if let Some(hook) = hook {
                hook();
            }
        }
        self.presentation().can_deliver_directly()
    }
    fn bot_owner_provider(&self) -> Option<ProviderKind> {
        self.base.bot_owner_provider()
    }
}

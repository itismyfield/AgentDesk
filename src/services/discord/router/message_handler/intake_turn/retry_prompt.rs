use super::*;
use crate::services::discord::router::response_format::retry_prompt_context::{render, store};
use crate::services::discord::turn_end_wip_warning;
use crate::services::turn_orchestrator::retry_prompt_codec::RetryPromptContext;

pub struct Prepared {
    pub context: RetryPromptContext,
    pub rendered: Option<String>,
}

pub fn ingress(reply: Option<String>, queued: bool, worker: bool) -> RetryPromptContext {
    if queued || worker {
        RetryPromptContext::restore(reply)
    } else {
        RetryPromptContext::raw(reply)
    }
}

pub async fn prepare(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    mut context: RetryPromptContext,
) -> Prepared {
    if context.may_select() && context.selected.wip.is_none() {
        let deadline = crate::utils::bridge_deadline::current();
        let scope = turn_end_wip_warning::stash_scope(provider, channel.get());
        context.selected.wip = store::peek(shared.pg_pool.as_ref(), &scope, deadline).await;
    }
    let rendered = render(&context);
    Prepared { context, rendered }
}

#[cfg(test)]
mod tests;

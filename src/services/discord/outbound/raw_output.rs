//! Immutable request context crosses formatting; each HTTP future owns its own PG guard.
use crate::domain::outbound::port::{DispatchMessagePostError, DispatchMessagePostErrorKind};
use crate::services::cluster::intake_router_hook::owner_record::output;
use poise::serenity_prelude::{self as serenity, ChannelId};
use std::{future::Future, pin::Pin, sync::Arc};

#[derive(Clone)]
struct Context {
    scope: Option<output::Scope>,
    artifact: Option<output::Artifact>,
    body: Arc<str>,
}

tokio::task_local! {
    static REQUEST_AUTHORITY: Context;
}

pub(in crate::services::discord) fn scope<T>(
    scope: Option<output::Scope>,
    artifact: Option<&output::Artifact>,
    body: &str,
    operation: impl Future<Output = T>,
) -> Pin<Box<impl Future<Output = T>>> {
    Box::pin(REQUEST_AUTHORITY.scope(
        Context {
            scope,
            artifact: artifact.cloned(),
            body: body.into(),
        },
        operation,
    ))
}

pub trait RequestError {
    fn rejected(&self) -> bool;
    fn authority(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self;
}

impl RequestError for serenity::Error {
    fn rejected(&self) -> bool {
        matches!(self, serenity::Error::Http(error) if error.status_code().is_some_and(|s| rejected_status(s.as_u16())))
    }
    fn authority(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        serenity::Error::Io(std::io::Error::other(error))
    }
}

impl RequestError for DispatchMessagePostError {
    fn rejected(&self) -> bool {
        self.http_status()
            .is_some_and(|s| rejected_status(s.as_u16()))
    }
    fn authority(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Self::new(
            DispatchMessagePostErrorKind::Other,
            error.into().to_string(),
        )
    }
}

fn rejected_status(status: u16) -> bool {
    matches!(status, 400 | 401 | 403 | 404 | 405 | 413 | 422 | 429)
}

pub(in crate::services::discord) async fn request_for_channel<T, E: RequestError>(
    channel: &str,
    raw: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    if let Ok(id) = channel.parse::<std::num::NonZeroU64>() {
        authorized(ChannelId::new(id.get()), raw).await
    } else {
        raw.await
    }
}

pub fn request<T, E: RequestError>(
    channel: ChannelId,
    raw: impl Future<Output = Result<T, E>>,
) -> Pin<Box<impl Future<Output = Result<T, E>>>> {
    authorized(channel, adk_runtime::services::discord_http::admitted(raw))
}

fn authorized<T, E: RequestError>(
    channel: ChannelId,
    raw: impl Future<Output = Result<T, E>>,
) -> Pin<Box<impl Future<Output = Result<T, E>>>> {
    Box::pin(async move {
        let Ok(context) = REQUEST_AUTHORITY.try_with(Clone::clone) else {
            return raw.await;
        };
        let guard = output::acquire(
            context.scope.as_ref(),
            &channel.get().to_string(),
            &context.body,
            context.artifact.as_ref(),
        )
        .await
        .map_err(E::authority)?;
        guard.run(raw).await.map_err(E::authority)?
    })
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

#[cfg(test)]
#[path = "transport_observation_tests.rs"]
pub(in crate::services::discord) mod tests;

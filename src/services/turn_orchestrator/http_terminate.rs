use futures::future::BoxFuture;
use sqlx::PgPool;

use super::RetiredExclusion;
use crate::db::dispatched_sessions::hosted_execution::HostedOwner;

pub trait Released: Send + Sized + 'static {
    fn released(self) -> BoxFuture<'static, Self> {
        Box::pin(async move { self })
    }
}

#[derive(Clone)]
pub struct Expected {
    pub owner: HostedOwner,
    pub dispatch: Option<String>,
    pub captured_dispatch: bool,
}

pub trait HttpTerminate {
    fn terminate_for_http<T, P>(
        &self,
        pool: PgPool,
        target: (String, String, Expected),
        reason: &str,
        postlude: P,
    ) -> impl Future<Output = ((&'static str, String), Option<T>)> + Send
    where
        T: Released,
        P: for<'a> FnOnce(&'a RetiredExclusion) -> BoxFuture<'a, T> + Send + 'static;
}

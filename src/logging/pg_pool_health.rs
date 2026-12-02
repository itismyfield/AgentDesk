use std::cell::Cell;
use std::fmt::Debug;
use std::future::Future;

use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::layer::Context;
use tracing_subscriber::registry::LookupSpan;

tokio::task_local! {
    static IDLE_PING_FAILED: Cell<bool>;
}

pub(crate) async fn observe_idle_ping<T>(operation: impl Future<Output = T>) -> (T, bool) {
    IDLE_PING_FAILED
        .scope(Cell::new(false), async {
            let result = operation.await;
            (result, IDLE_PING_FAILED.with(Cell::get))
        })
        .await
}

pub(crate) fn layer<S>() -> impl Layer<S>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    // SQLx reports the failed ping before discarding the connection and retrying acquire.
    IdlePingFailures.with_filter(filter_fn(|meta| {
        meta.target() == "sqlx_core::pool::inner"
            && *meta.level() == Level::INFO
            && meta.fields().field("error").is_some()
    }))
}

struct IdlePingFailures;

impl<S: Subscriber> Layer<S> for IdlePingFailures {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        let _ = IDLE_PING_FAILED.try_with(|failed| event.record(&mut PingMessage(failed)));
    }
}

struct PingMessage<'a>(&'a Cell<bool>);

impl Visit for PingMessage<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        if field.name() == "message"
            && format!("{value:?}") == "ping on idle connection returned error"
        {
            self.0.set(true);
        }
    }
}

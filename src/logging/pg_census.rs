use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tracing::{Event, Span, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::layer::Context;
use tracing_subscriber::registry::LookupSpan;

// The pre-census tests can still count real SQLx events for the held-gate control.
#[derive(Clone, Default)]
struct Census(Arc<AtomicU64>);

struct Counts {
    sql: HashMap<u64, SqlCounts>,
    paths: HashMap<String, PathCounts>,
    overflow_events: u64,
}

struct SqlCounts {
    summary: String,
    calls: u64,
    zero_rows: u64,
    elapsed_us: u64,
}

#[derive(Debug)]
struct PathCounts {
    statements: u64,
    acquires: u64,
}

impl Census {
    fn new(_: usize) -> Self {
        Self::default()
    }

    fn layer<S>(&self) -> impl Layer<S>
    where
        S: Subscriber + for<'a> LookupSpan<'a>,
    {
        self.clone()
            .with_filter(filter_fn(|meta| meta.target() == "sqlx::query"))
    }

    fn snapshot(&self) -> Counts {
        Counts {
            sql: HashMap::new(),
            paths: HashMap::from([(
                "unscoped".into(),
                PathCounts {
                    statements: self.0.load(Ordering::Relaxed),
                    acquires: 0,
                },
            )]),
            overflow_events: 0,
        }
    }
}

impl<S> Layer<S> for Census
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_event(&self, _: &Event<'_>, _: Context<'_, S>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

fn path(_: &'static str) -> Span {
    Span::none()
}

pub(crate) mod tests {
    use super::*;
    use crate::db::auto_queue::test_support::TestPostgresDb;
    use crate::logging::{intake_timing, test_capture};
    use sqlx::postgres::PgPoolOptions;
    use std::collections::BTreeMap;
    use std::future::Future;
    use std::io::{self, Write};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;
    use tracing::Instrument as _;
    use tracing_subscriber::EnvFilter;
    use tracing_subscriber::fmt::writer::MakeWriter;
    use tracing_subscriber::layer::SubscriberExt as _;

    pub(crate) async fn count_statements<T>(future: impl Future<Output = T>) -> (T, u64) {
        let census = Census::new(4_096);
        test_capture::pin_callsite_interest();
        let _default =
            tracing::subscriber::set_default(tracing_subscriber::registry().with(census.layer()));
        let result = future
            .instrument(path("owner_cleanup.advance_pending"))
            .await;
        let statements = census
            .snapshot()
            .paths
            .values()
            .map(|row| row.statements)
            .sum();
        (result, statements)
    }

    #[derive(Clone, Default)]
    struct Lines(Arc<Mutex<Vec<u8>>>);

    impl Write for Lines {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for Lines {
        type Writer = Self;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn census_counts_each_statement_by_sql_and_path() {
        const X: &str = "SELECT $1::int4 WHERE $1 > 0";
        const Y: &str = "SELECT $1::int4 WHERE $1 < 0";
        let db = TestPostgresDb::create().await;
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .acquire_time_level(log::LevelFilter::Debug)
            .connect(&db.database_url)
            .await
            .unwrap();
        let census = Census::new(4_096);
        let lines = Lines::default();
        let fmt = tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(lines.clone())
            .with_filter(EnvFilter::new(crate::logging::DEFAULT_TRACING_DIRECTIVE));
        test_capture::pin_callsite_interest();
        let default = tracing::subscriber::set_default(
            tracing_subscriber::registry()
                .with(fmt)
                .with(intake_timing::layer())
                .with(census.layer()),
        );

        async {
            let trace = intake_timing::begin(1, Instant::now());
            async {
                for sql in [X, X, Y] {
                    sqlx::query(sqlx::AssertSqlSafe(sql))
                        .bind(1)
                        .fetch_optional(&pool)
                        .await
                        .unwrap();
                }
            }
            .instrument(trace.clone())
            .await;
            trace.in_scope(|| intake_timing::settle(None));
        }
        .instrument(path("a"))
        .await;
        sqlx::query(X).bind(1).fetch_one(&pool).await.unwrap();

        let counts = census.snapshot();
        drop(default);
        pool.close().await;
        db.drop().await;

        assert_eq!(
            counts.sql.len(),
            2,
            "the SQLs share the same four-word summary"
        );
        let calls = counts
            .sql
            .values()
            .map(|row| (row.calls, row.zero_rows))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(calls, BTreeMap::from([(1, 1), (3, 0)]));
        for row in counts.sql.values() {
            assert_eq!(row.summary, "SELECT $1::int4 WHERE $1");
        }
        let a = &counts.paths["a"];
        let unscoped = &counts.paths["unscoped"];
        assert_eq!((a.statements, a.acquires), (3, 3));
        assert_eq!((unscoped.statements, unscoped.acquires), (1, 1));
        let output = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
        let timing = output
            .lines()
            .find(|line| line.contains("[intake-timing]"))
            .unwrap();
        assert_eq!(intake_timing::tests::field(timing, "db_ops"), "3");
        assert_eq!(intake_timing::tests::field(timing, "acquires"), "3");
        assert!(!output.contains("sqlx::query"), "{output}");
        assert!(!output.contains("sqlx::pool::acquire"), "{output}");
    }

    #[test]
    fn census_counts_overflow_beyond_cap() {
        let census = Census::new(4);
        test_capture::pin_callsite_interest();
        tracing::subscriber::with_default(
            tracing_subscriber::registry().with(census.layer()),
            || {
                for sql in [
                    "SELECT 1", "SELECT 2", "SELECT 3", "SELECT 4", "SELECT 5", "SELECT 1",
                ] {
                    tracing::debug!(target: "sqlx::query", summary = sql, db.statement = "", rows_returned = 1_u64, elapsed_secs = 0.0025);
                }
            },
        );

        let counts = census.snapshot();
        assert_eq!(counts.overflow_events, 1);
        assert_eq!(counts.sql.len(), 4);
        let calls = counts
            .sql
            .values()
            .map(|row| (row.summary.as_str(), row.calls))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(
            calls,
            BTreeMap::from([
                ("SELECT 1", 2),
                ("SELECT 2", 1),
                ("SELECT 3", 1),
                ("SELECT 4", 1)
            ])
        );
        for row in counts.sql.values() {
            assert_eq!(row.elapsed_us, row.calls * 2_500);
        }
        assert_eq!(counts.paths["unscoped"].statements, 6);
    }
}

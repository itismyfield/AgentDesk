use std::io;
use std::time::Duration;

use sqlx::Connection;
use sqlx::postgres::PgPoolOptions;

// Include response drain and exceed relay_dead_letter's 3s statement timeout
// and ownership execution's 2s lock timeout before discarding.
pub(crate) const RETURN_CLEANUP_BUDGET: Duration = Duration::from_secs(5);
pub(crate) fn with_return_cleanup(options: PgPoolOptions, budget: Duration) -> PgPoolOptions {
    options.after_release(move |conn, meta| {
        Box::pin(async move {
            let result = if conn.is_in_transaction() {
                Err(sqlx::Error::Protocol(
                    "returned connection retained transaction depth".into(),
                ))
            } else {
                match tokio::time::timeout(budget, async {
                    // SQLx drains ReadyForQuery and returns BeginFailed when this probe
                    // leaves the server idle. A server transaction yields a rollback guard.
                    match conn.begin_with("SELECT 1 /* pool return state */").await {
                        Err(sqlx::Error::BeginFailed) => Ok(false),
                        Err(error) => Err(error),
                        Ok(transaction) => {
                            transaction.rollback().await?;
                            Ok(true)
                        }
                    }
                })
                .await
                {
                    Ok(result) => result,
                    Err(_) => Err(sqlx::Error::Io(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "pool return cleanup exceeded its budget",
                    ))),
                }
            };
            match result {
                Ok(carried_transaction) => {
                    if carried_transaction {
                        tracing::warn!(age = ?meta.age,
                            "returned connection carried an open transaction; rolled back");
                    }
                    Ok(true)
                }
                Err(error) => {
                    let sqlstate = error.as_database_error().and_then(|error| error.code());
                    tracing::warn!(%error, sqlstate = sqlstate.as_deref(), age = ?meta.age,
                        "discarding returned connection after cleanup failure");
                    Err(error)
                }
            }
        })
    })
}

use std::{sync::LazyLock, time::Duration};

use super::db_ops::{POLICY_DB_WARN_THRESHOLD, compact_sql};
use crate::logging::observation::{Change, Observations};

const LOG_TARGET: &str = concat!(env!("CARGO_CRATE_NAME"), "::engine::ops::db_ops");

pub(super) fn observe(
    origin: &'static str,
    sql: &str,
    translated_sql: &str,
    elapsed: Duration,
    row_count: usize,
) {
    static OBSERVATIONS: LazyLock<Observations<(&'static str, blake3::Hash), bool>> =
        LazyLock::new(Observations::default);
    let slow = elapsed >= POLICY_DB_WARN_THRESHOLD;
    let key = (origin, blake3::hash(translated_sql.as_bytes()));
    let change = OBSERVATIONS.record(key, slow);

    if slow {
        adk_runtime::log_observation!(
            change, WARN, target: LOG_TARGET,
            elapsed_ms = elapsed.as_millis(),
            row_count,
            sql = %compact_sql(sql),
            translated_sql = %compact_sql(translated_sql),
            "policy db query slow"
        );
    } else if change == Change::Changed {
        tracing::info!(
            target: LOG_TARGET,
            elapsed_ms = elapsed.as_millis(),
            row_count,
            sql = %compact_sql(sql),
            translated_sql = %compact_sql(translated_sql),
            "policy db query recovered"
        );
    }
}

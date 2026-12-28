use crate::db::postgres::shared_config::Setting;
use crate::services::discord::{internal_api, session_locator::before_deadline};
use std::time::Instant;

pub async fn peek(
    pool: Option<&sqlx::PgPool>,
    scope: &str,
    deadline: Option<Instant>,
) -> Option<String> {
    let setting = Setting("turn_end_wip_warning", scope);
    before_deadline(deadline, internal_api::get_kv_value_async(pool, setting))
        .await?
        .ok()
        .flatten()
}

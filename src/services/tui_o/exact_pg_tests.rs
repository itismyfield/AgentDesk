use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::tui_o::exact_episode::*;
use crate::services::tui_o::exact_pg::*;
use uuid::Uuid;

#[cfg(unix)]
#[tokio::test]
async fn exact_duplicate_pg_full_fields_and_legacy_same_key_other_attempt() {
    crate::services::discord::exact_duplicate_pg_full_fields_and_legacy_same_key_other_attempt()
        .await;
}


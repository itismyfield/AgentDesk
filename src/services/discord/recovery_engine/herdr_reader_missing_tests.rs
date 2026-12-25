//! Missing and unreadable panes through the restart reader and the durable row.
use super::*;
use crate::db::dispatched_sessions::hosted_execution::{HostedLookupKey, load_hosted_execution_pg};
use crate::services::provider::ProviderKind;

fn check(missing: bool, shell: bool, provider: ProviderKind) {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    let _hosts = crate::config::session_hosts::force_for_test(Some(NODE), &[]);
    let mut record = record(&rig);
    record.owner.runtime_root = crate::config::runtime_root().unwrap().display().to_string();
    record.source_ref.runtime_root = record.owner.runtime_root.clone();
    record.owner.provider = provider.as_str().to_owned();
    record.owner.logical_key = provider.build_tmux_session_name("p9c-reader");
    record.source_ref.logical_key = record.owner.logical_key.clone();
    record.source_ref.provider = record.owner.provider.clone();
    record.expected.as_mut().unwrap().binding_provider = record.owner.provider.clone();
    let (db, pool, row) = runtime.block_on(async {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id, hosted_execution) VALUES ($1, $5, 'idle', 'discord_channel', $2, $3, $4)")
            .bind(&record.owner.logical_key)
            .bind(&record.owner.discord_token_hash)
            .bind(&record.owner.channel_id)
            .bind(serde_json::to_value(&record).unwrap())
            .bind(provider.as_str())
            .execute(&pool).await.unwrap();
        let HostedLookup::Found(row) = load_hosted_execution_pg(&pool, HostedLookupKey::SessionKey(&record.owner.logical_key)).await else { panic!("stored row"); };
        (db, pool, row)
    });
    if missing {
        rig.show_panes(&[]);
    } else if shell {
        rig.run_provider(&rig.context(NONCE), false);
        rig.show_panes(&[PANE]);
        rig.foreground(&[SHELL]);
    }
    let mut shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    std::sync::Arc::get_mut(&mut shared).unwrap().token_hash =
        record.owner.discord_token_hash.clone();
    if provider == ProviderKind::Codex {
        use crate::services::discord::recovery_engine::herdr_reader::reconnect_restarted_herdr_with_shared;
        assert_eq!(shared.provider, ProviderKind::Claude);
        assert!(shared.health_registry().is_none());
        let _switch = crate::services::turn_host::force_codex_switch_for_test(Some(true));
        let _runtime = runtime.enter();
        reconnect_restarted_herdr_with_shared(&shared, &provider);
    } else if shell {
        use crate::services::herdr_launch::retire::{RetireRefusal, Scope};
        use crate::services::session_host::registry;
        let result = runtime.block_on(registry::retire(&pool, &row, Scope::Missing));
        assert!(
            matches!(
                result,
                Err(RetireRefusal::Unproven("pane is not confirmed missing"))
            ),
            "automatic recovery accepts only Missing"
        );
    } else {
        let result = reconnect_unless_pending(runtime.handle(), &pool, &record, &shared, &row).0;
        assert_eq!(result == Reconnect::Retired, missing);
    }
    let actual = runtime.block_on(load_hosted_execution_pg(
        &pool,
        HostedLookupKey::SessionKey(&record.owner.logical_key),
    ));
    let HostedLookup::Found(actual) = actual else {
        panic!("read row");
    };
    let HostedRecord::Known(actual) = actual.record else {
        panic!("known row");
    };
    if missing {
        assert_eq!(actual.state, HostedState::Retired);
    } else {
        assert_eq!(*actual, record, "unreadable is not Missing");
    }
    assert!(rig.sends().is_empty(), "reconnect never writes a pane");
    runtime.block_on(async {
        pool.close().await;
        db.drop().await;
    });
}

#[test]
fn a_missing_bound_pane_is_retired_by_the_restart_reader_pg() {
    check(true, false, ProviderKind::Claude);
}

#[test]
fn an_unreadable_bound_pane_is_kept_by_the_restart_reader_pg() {
    check(false, false, ProviderKind::Claude);
}

#[test]
fn automatic_missing_retire_does_not_retire_an_ended_shell_pg() {
    check(false, true, ProviderKind::Claude);
}

#[test]
fn one_shared_runtime_retires_a_missing_codex_row_on_the_codex_pass_pg() {
    check(true, false, ProviderKind::Codex);
}

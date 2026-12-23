use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::provider::ProviderKind;
use crate::services::turn_host::{
    ExecutionMode, HerdrRefusal, TurnHost, for_key, refusal_before_turn,
};

#[tokio::test]
async fn s1_unconfigured_tui_refuses_and_process_remains_nonterminal_pg() {
    let hosts = crate::config::session_hosts::force_for_test(Some("s1-local"), &[]);
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 69_184_201;
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let logical = "s1-unplaced";
        let key = || async { Some(logical.to_owned()) };
        assert!(matches!(
            for_key(
                Some(&pool),
                &provider,
                channel,
                Some(logical),
                true,
                ExecutionMode::Interactive
            )
            .await,
            TurnHost::Refused(HerdrRefusal::HostUnconfigured)
        ));
        assert!(matches!(
            refusal_before_turn(
                Some(&pool),
                &provider,
                channel,
                key,
                true,
                ExecutionMode::Interactive
            )
            .await,
            Some(HerdrRefusal::HostUnconfigured)
        ));
        assert!(matches!(
            for_key(
                Some(&pool),
                &provider,
                channel,
                Some(logical),
                true,
                ExecutionMode::NonTerminal
            )
            .await,
            TurnHost::NonTerminal
        ));
        assert_eq!(
            refusal_before_turn(
                Some(&pool),
                &provider,
                channel,
                key,
                true,
                ExecutionMode::NonTerminal
            )
            .await,
            Some(crate::services::turn_host::HerdrRefusal::HostUnconfigured)
        );
    }
    pool.close().await;
    db.drop().await;
    drop(hosts);
}

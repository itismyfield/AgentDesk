use super::*;
use crate::services::cluster::intake_router_hook::owner_record::output;
use crate::services::discord::krx_tui_o_test_host::repost_io_support::{
    CHANNEL, Mock, Reply, reply,
};
use crate::services::provider::ProviderKind;
use crate::services::tui_o::writer::agy_delivery::{Piece, replay_test_support::Scenario};
use serde_json::json;

fn gateway(mock: &Mock) -> GatewayPort {
    GatewayPort::new(
        Arc::new(
            serenity::HttpBuilder::new("test-token")
                .proxy(mock.base.clone())
                .ratelimiter_disabled(true)
                .build(),
        ),
        42,
    )
}

fn history(id: u64, piece: &Piece) -> Reply {
    let page = json!([{
        "id":id.to_string(),"channel_id":CHANNEL.to_string(),"content":piece.payload,
        "author":{"id":"42","username":"bot","discriminator":"0001","avatar":null},
        "timestamp":"2026-11-02T00:00:00+00:00","edited_timestamp":null,
        "tts":false,"mention_everyone":false,"mentions":[],"mention_roles":[],
        "attachments":[],"embeds":[{"type":"rich","footer":{"text":piece.correlation}}],
        "pinned":false,"type":0
    }]);
    reply("200 OK", &[], &page.to_string())
}

#[tokio::test]
async fn confirm_first_imsg_piece_after_lost_post_reply() {
    let root = tempfile::tempdir().unwrap();
    let turn = Scenario::new(
        root.path(),
        CHANNEL,
        (1 << 63) | 7,
        &"answer\n".repeat(700),
        None,
    );
    let first = &turn.plan.body[0];
    let next = &turn.plan.body[1];
    let mock = Mock::start(vec![
        history(1 << 22, next),
        Reply::Drop,
        history(2 << 22, first),
        history(4 << 22, first),
        Reply::Drop,
        history(3 << 22, next),
    ])
    .await;
    let port = gateway(&mock);
    turn.prepare(&port).await;
    assert!(!turn.advance(&port).await);
    assert!(turn.advance(&port).await);
    assert_eq!(
        mock.requests()
            .iter()
            .filter(|(_, body)| !body.is_empty())
            .count(),
        1
    );
    assert!(turn.advance(&port).await);
    assert!(!turn.advance(&port).await);
    assert!(
        !turn.advance(&port).await,
        "an older match predates the second piece"
    );
    let requests = mock.requests();
    assert_eq!(requests.len(), 6);
    assert_eq!(
        requests.iter().filter(|(_, body)| !body.is_empty()).count(),
        2
    );
}

#[tokio::test]
async fn post_checks_current_db_owner() {
    let provider = ProviderKind::Antigravity.as_str();
    let (db, pool, origin) =
        output::tests::fixture_for_provider(&CHANNEL.to_string(), provider).await;
    let root = tempfile::tempdir().unwrap();
    let turn = Scenario::new(root.path(), CHANNEL, 90001, "answer", Some(&origin));
    let floor = || history(1 << 22, &turn.plan.footer);
    let mock = Mock::start(vec![floor(), floor()]).await;
    let scope = output::Scope {
        pool: db.single_pool().await,
        provider: provider.into(),
    };
    let hold = scope.pool.acquire().await.unwrap();
    let port = gateway(&mock).with_owner_scope(scope);
    turn.prepare(&port).await;
    assert!(
        tokio::time::timeout(Duration::from_secs(1), turn.advance(&port))
            .await
            .is_err()
    );
    assert_eq!(mock.requests().len(), 1);
    let retryable = turn.prepared();
    drop(hold);
    output::tests::revoke(&pool, &origin).await;
    assert!(!turn.advance(&port).await);
    assert!(mock.requests().iter().all(|(_, body)| body.is_empty()));
    assert!(
        retryable && turn.prepared(),
        "no POST started while waiting for the DB owner"
    );
}

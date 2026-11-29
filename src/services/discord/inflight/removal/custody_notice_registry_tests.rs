//! Input notices of kept custody copies against the registry's delivery evidence, at enqueue and
//! again before the outbox sends them.

use super::custody_notice::enqueue_custody_notices;
use super::custody_notice_tests::{
    NativeOutcome, custody, finish, harness, native_attempt, rows, tui_direct,
};
use super::nondestructive_loader_tests::CLAUDE;
use super::*;
use std::sync::Arc;

// Contract: once a follower delivers a message, its kept refused copy raises no input notice and a
// queued one is cancelled before send; undelivered input and lost output keep their notices.
#[tokio::test(flavor = "current_thread")]
async fn delivered_message_withdraws_its_input_notice_before_send_pg() {
    use crate::server::outbox_worker::{drain_message_outbox_once, origin_fixture::Discord};
    use crate::services::discord::{
        bot_role::UtilityBotRole, session_notice_delivery::register_test_provider,
    };
    use crate::services::tui_input::human_frame::history::v2::native::Disposition;
    use crate::services::tui_input::human_frame::history::v2::native_support::Fixture;

    let (env, db, pool) = harness("input notice against delivery evidence")
        .await
        .expect("mandatory PostgreSQL fixture");
    let mock = Discord::new().await;
    let registry = mock.registry().await;
    let http = registry
        .utility_bot_http_clone(UtilityBotRole::Notify)
        .await
        .unwrap();
    let runtime = env.dir().with_file_name("");
    let (delivered, undelivered, lost) = (72_285_100, 72_285_200, 72_285_300);
    let mut providers = Vec::new();
    for channel in [delivered, undelivered, lost] {
        let (http, pool) = (http.clone(), pool.clone());
        let provider = register_test_provider(&registry, CLAUDE.as_str(), channel, http, pool);
        providers.push(provider.await);
        let attempt = format!("refused-{channel}");
        native_attempt(&runtime, channel, &attempt, NativeOutcome::NotSent);
    }
    tui_direct(&env, lost, true);
    super::boot_custody::preserve_before_boot_reap(&env.dir(), &CLAUDE);
    let custody = custody(&env);
    assert_eq!(
        enqueue_custody_notices(&custody, &CLAUDE, Some(&pool)).await,
        3
    );

    // A follower then executes each message; its settled record lands in the passive list.
    let mut frames = serde_json::json!({"version":3,"live":[],"planned":[],"passive":[]});
    for channel in [delivered, lost] {
        let path = runtime.join(format!("follower-{channel}.json"));
        let execution = format!("follower-{channel}");
        let target =
            serde_json::json!({"host":"herdr","owner":"fixture-pane","execution_nonce":execution});
        let f = Fixture::at_message(path.clone(), channel, channel + 1, false, target);
        let outcome = Fixture::outcome(Disposition::Executed);
        let (h, ns) = (&f.history, "native-fixture");
        assert!(h.record_native_outcome(ns, &f.ticket, &outcome).unwrap());
        assert!(h.ack_native_cleanup(ns, &f.ticket, &outcome).unwrap());
        let identity = &f.ticket.key["identity"];
        h.project(&serde_json::json!({"namespace":ns,"head_injection":null,
            "retained_inputs":[],"terminal_identities":[{"identity":identity}]}))
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let passive = value["passive"].as_array().unwrap().clone();
        frames["passive"].as_array_mut().unwrap().extend(passive);
    }
    fs::write(runtime.join("injected_frames.json"), frames.to_string()).unwrap();

    let shared = Arc::new(pool.clone());
    for _ in 0..3 {
        drain_message_outbox_once(&shared, &registry, "send-custody-notices").await;
    }
    let again = enqueue_custody_notices(&custody, &CLAUDE, Some(&pool)).await;
    let posts = mock.posts();
    let entries = rows(&pool).await;
    finish(db, pool).await;

    let status = |channel: u64| {
        let target = format!("channel:{channel}");
        let row = entries.iter().find(|row| row.0 == target);
        row.map(|row| row.6.clone())
    };
    assert_eq!(again, 0, "a withdrawn input notice is not queued again");
    assert_eq!(entries.len(), 3);
    assert_eq!(status(delivered).as_deref(), Some("cancelled"));
    assert_eq!(status(undelivered).as_deref(), Some("sent"));
    assert_eq!(status(lost).as_deref(), Some("sent"));
    let mut first: Vec<_> = posts
        .iter()
        .filter_map(|post| {
            post.1["content"]
                .as_str()?
                .lines()
                .next()
                .map(str::to_owned)
        })
        .collect();
    first.sort();
    assert_eq!(first.len(), 2, "{first:?}");
    assert!(
        first
            .iter()
            .any(|line| line.contains("이 턴의 입력이 전달되지 않았습니다"))
    );
    assert!(
        first
            .iter()
            .any(|line| line.contains("출력 일부가 전달되지 않았을 수 있음"))
    );
}

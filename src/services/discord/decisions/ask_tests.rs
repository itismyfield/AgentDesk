//! The rules an ask's options must keep before anything is stored.
use super::*;
use serde_json::json;

fn rule(options: serde_json::Value) -> Result<usize, &'static str> {
    let body = json!({"agent_id": "a", "target": {"channel_id": "7"}, "ref": "r", "title": "t",
        "options": options});
    let ask: Ask = serde_json::from_value(body).unwrap();
    ask.stored_options().map(|options| options.len())
}

/// Two to five options, names that cannot be confused with each other or with a reply's option
/// number, and a recommendation for every option or for none.
#[test]
fn decision_ask_options_are_distinct_words_with_a_whole_recommendation() {
    let label = |name: &str| json!({"label": name});
    let percent =
        |name: &str, percent: i64| json!({"label": name, "recommendation_percent": percent});
    assert_eq!(rule(json!([label(" 진행 "), label("축소")])), Ok(2));
    assert_eq!(rule(json!([percent("a", 70), percent("b", 30)])), Ok(2));
    let names = "option_names_must_be_distinct_words";
    let whole = "recommendation_must_cover_every_option_and_sum_to_100";
    let refused = [
        (json!([label("a")]), "options_must_be_two_to_five"),
        (
            json!([
                label("a"),
                label("b"),
                label("c"),
                label("d"),
                label("e"),
                label("f")
            ]),
            "options_must_be_two_to_five",
        ),
        (json!([label("a"), label(" a")]), names),
        (json!([label("a"), {"label": "b", "key": "a"}]), names),
        (json!([label("2"), label("b")]), names),
        (json!([label("2번"), label("b")]), names),
        (json!([label(" "), label("b")]), names),
        (json!([percent("a", 70), label("b")]), whole),
        (json!([percent("a", 70), percent("b", 20)]), whole),
        (json!([percent("a", 130), percent("b", -30)]), whole),
    ];
    for (options, expected) in refused {
        assert_eq!(rule(options.clone()), Err(expected), "{options}");
    }
}

#[tokio::test]
async fn decision_publication_journal_keeps_one_post_authority_and_receipt_pg() {
    use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
    use requests::{PublicationOutcome, PublicationState};

    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let capability = "requester-hash";
    let scope = (7, 7);
    let body = json!({"agent_id": "a", "target": {"channel_id": "7"}, "ref": "r", "title": "t",
        "options": [{"label": "Proceed"}, {"label": "Pause"}]});
    let ask: Ask = serde_json::from_value(body.clone()).unwrap();
    let (id, created, initial) = store(&pool, &ask, scope, capability).await.unwrap();
    assert!(created);
    assert_eq!(initial.publication, PublicationState::Pending);

    let begin = || requests::begin_publication(&pool, id, 11, 12, 13);
    let (first, second) = await_within(async { tokio::join!(begin(), begin()) }, WAIT_CAP).await;
    assert_ne!(first.unwrap(), second.unwrap());

    // A later call sees a potentially sent post and cannot retarget or arm another one.
    assert!(
        !requests::begin_publication(&pool, id, 21, 22, 23)
            .await
            .unwrap()
    );
    let (same, created, posting) = store(&pool, &ask, scope, capability).await.unwrap();
    assert_eq!((same, created), (id, false));
    assert_eq!(posting.publication, PublicationState::Posting);
    assert_eq!(posting.forum_id.as_deref(), Some("11"));
    assert!(
        requests::settle_publication(
            &pool,
            id,
            PublicationOutcome::Disabled {
                thread_id: 14,
                message_id: 15,
            },
        )
        .await
        .unwrap()
    );
    assert!(
        !requests::settle_publication(&pool, id, PublicationOutcome::Rejected("late rejection"))
            .await
            .unwrap()
    );
    let (_, _, settled) = store(&pool, &ask, scope, capability).await.unwrap();
    let shown = requests::load_owned(&pool, id, capability)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(shown.publication, settled);
    assert_eq!(settled.publication, PublicationState::Disabled);
    assert_eq!(settled.forum_thread_id.as_deref(), Some("14"));
    assert_eq!(settled.forum_message_id.as_deref(), Some("15"));

    let mut rejected_body = body;
    rejected_body["ref"] = json!("rejected");
    let rejected: Ask = serde_json::from_value(rejected_body).unwrap();
    let (rejected_id, _, _) = store(&pool, &rejected, scope, capability).await.unwrap();
    assert!(
        requests::begin_publication(&pool, rejected_id, 11, 12, 13)
            .await
            .unwrap()
    );
    let error = "decision_post_forbidden";
    assert!(
        requests::settle_publication(&pool, rejected_id, PublicationOutcome::Rejected(error))
            .await
            .unwrap()
    );
    let (_, _, rejected) = store(&pool, &rejected, scope, capability).await.unwrap();
    assert_eq!(rejected.publication, PublicationState::PostFailed);
    assert_eq!(rejected.publication_error.as_deref(), Some(error));
    pool.close().await;
    db.drop().await;
}

use super::*;
use crate::services::discord::health::test_support::MockDiscord;

#[tokio::test(flavor = "current_thread")]
async fn a_deferred_open_route_input_the_mailbox_drops_is_asked_for_once() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (queued, dropped) = (8_515_101_u64, 8_515_111_u64);
    let fixture = ChannelId::new(dropped);
    let mock = MockDiscord::start().await;
    let shared = crate::services::discord::make_shared_data_for_tests();
    shared.mailboxes.insert_reply_dropping_for_test(fixture);
    let deps = deps(&mock.http, &shared);
    // The second delivery of each input: a duplicate of the queued one, a repeat of the lost one.
    for channel in [queued, queued, dropped, dropped] {
        let admission = IntakeAdmission::DeferredOpenRoute {
            target_instance_id: "peer-node".into(),
            prepared_uploads: Default::default(),
        };
        let input = submission_for_admission(ChannelId::new(channel), channel + 1);
        super::super::finish_text_intake_admission(&deps, admission, input)
            .await
            .expect("an open-route deferral returns to its caller");
    }
    let notices = |channel: u64| {
        let lost = |request: &&String| request.contains("큐에 넣지 못해");
        mock.requests_for(channel).iter().filter(lost).count()
    };
    assert_eq!(notices(queued), 0, "a duplicate is absorbed silently");
    assert_eq!(notices(dropped), 1, "a lost input is asked for once");
    shared.mailboxes.remove_fixture_for_test(fixture);
}

use super::*;
use crate::services::discord::router::enqueue_loss::test_logs::Logs;
use crate::services::discord::test_fixtures::discord_http::MockDiscord;

pub(super) async fn defer_open_route(
    deps: &IntakeDeps<'_>,
    channel: u64,
    message: u64,
) -> Result<(), crate::services::discord::Error> {
    let admission = IntakeAdmission::DeferredOpenRoute {
        target_instance_id: "peer-node".into(),
        prepared_uploads: Default::default(),
    };
    let input = submission_for_admission(ChannelId::new(channel), message);
    super::super::finish_text_intake_admission(deps, admission, input).await
}

pub(super) fn lost_notices(mock: &MockDiscord, channel: u64) -> usize {
    let lost = |request: &&String| request.contains("큐에 넣지 못해");
    mock.requests_for(channel).iter().filter(lost).count()
}

#[tokio::test(flavor = "current_thread")]
async fn a_deferred_open_route_input_the_mailbox_drops_is_asked_for_once() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (queued, dropped) = (8_515_101_u64, 8_515_111_u64);
    let fixture = ChannelId::new(dropped);
    let (mock, (logs, _logs)) = (MockDiscord::start().await, Logs::install());
    let shared = crate::services::discord::make_shared_data_for_tests();
    shared.mailboxes.insert_reply_dropping_for_test(fixture);
    let deps = deps(&mock.http, &shared);
    // The second delivery of each input: a duplicate of the queued one, a repeat of the lost one.
    for channel in [queued, queued, dropped, dropped] {
        defer_open_route(&deps, channel, channel + 1)
            .await
            .expect("an open-route deferral returns to its caller");
    }
    let warned = |channel: u64| logs.lost_warnings("open_route_deferred", channel + 1);
    assert_eq!((lost_notices(&mock, queued), warned(queued)), (0, 0));
    assert_eq!(
        (lost_notices(&mock, dropped), warned(dropped)),
        (1, 2),
        "a lost input is asked once and warned per refusal"
    );
    shared.mailboxes.remove_fixture_for_test(fixture);
}

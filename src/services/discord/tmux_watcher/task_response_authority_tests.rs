use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui, ProcessBackend};
use crate::services::discord::recovery_engine::o_cut_recorder::start_watching;
use crate::services::tui_o::channel_policy::{Adoption, BodyCheck};
use crate::services::tui_o::cutover::test_override;

const BODY: &str = "ADK-C1A-watcher-task-response-body";

/// A watcher task response that sends no body (failed preparation, a sink-held claim, a delivered
/// or sent response, an owned one whose bot identity lookup fails) leaves a pending adoption.
#[tokio::test]
async fn a_watcher_task_response_that_sends_no_body_leaves_a_pending_adoption() {
    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::a_watcher_task_response_that_sends_no_body_leaves_a_pending_adoption"
    )) {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(temp.path());
    let shared = crate::services::discord::make_shared_data_for_tests();
    let cases = [
        ("unprepared", 4_325_410u64),
        ("wait", 4_325_411),
        ("delivered", 4_325_412),
        ("sent", 4_325_413),
        ("identity", 4_325_414),
    ];
    let channels: Vec<_> = cases.iter().map(|&(_, ch)| (ch, ClaudeTui)).collect();
    let _candidates = test_override::force_candidates(&channels);
    for (case, channel) in cases {
        let session = format!("AgentDesk-claude-c1a-{case}");
        let jsonl = temp.path().join(format!("{case}.jsonl"));
        let _tui = test_override::bind_claude_tui_session(&session, &jsonl.to_string_lossy());
        let turn_key = task_delivery::durable_response_turn_key(
            channel, "claude", &session, 0, "", None, 4_300, BODY,
        );
        if !matches!(case, "unprepared" | "identity") {
            let claim = task_delivery::claim_task_response_delivery(
                None,
                channel,
                "claude",
                &session,
                &format!("c1a-{case}-event"),
                &turn_key,
                channel + 1,
                task_delivery::ResponseDeliveryOwner::Sink,
            )
            .await;
            let Ok(task_delivery::ResponseDeliveryClaimOutcome::Owned(claim)) = claim else {
                panic!("{case}: the sink owns the response first: {claim:?}");
            };
            match case {
                "delivered" => task_delivery::mark_task_response_delivered(None, &claim).await,
                "sent" => task_delivery::record_task_response_sent_bounded(None, &claim).await,
                _ => Ok(()),
            }
            .unwrap();
        }
        // A fresh context claims the response for the watcher; the recorder answers no bot user.
        let context = (case == "identity").then(|| {
            task_delivery::TaskNotificationContext::from_stream_json(
                &serde_json::json!({
                    "type": "system", "subtype": "task_notification", "task_id": "c1a-identity",
                    "tool_use_id": "toolu-c1a-identity", "status": "completed",
                    "summary": "background work", "task_notification_kind": "background"
                }),
                &crate::services::session_backend::StreamLineState::new(),
            )
            .expect("task context")
        });
        let check = BodyCheck::watch(channel, BODY);
        let recorder = start_watching(channel, check.clone(), false).await;
        let previously_sent = matches!(case, "delivered" | "sent");
        let mut inflight = InflightTurnState::new(
            ProviderKind::Claude,
            channel,
            None,
            1,
            channel + 2,
            0,
            "prompt".into(),
            None,
            Some(session.clone()),
            None,
            None,
            0,
        );
        inflight.runtime_kind = Some(ClaudeTui);
        let mut placeholder = previously_sent.then(|| MessageId::new(channel + 1));
        let (mut restored, mut last_edit) = (previously_sent, String::from("preview"));
        let (mut retry, mut visible, mut present, mut response_claim) = (false, false, false, None);
        let outcome = apply_watcher_task_response(
            &recorder.http,
            &shared,
            &ProviderKind::Claude,
            ChannelId::new(channel),
            &session,
            TaskNotificationKind::Background,
            context.as_ref(),
            &turn_key,
            None,
            None,
            4_300,
            BODY,
            true,
            WatcherTaskResponseLocals {
                inflight: (case != "identity").then_some(&inflight),
                census_source:
                    crate::services::discord::outbound::body_census::BodySource::inherited(),
                placeholder_msg_id: &mut placeholder,
                placeholder_from_restored_inflight: &mut restored,
                last_edit_text: &mut last_edit,
                retry_terminal_delivery_from_offset: &mut retry,
                tui_direct_anchor_terminal_body_visible: &mut visible,
                tui_direct_anchor_or_lease_present_for_lifecycle: &mut present,
                task_response_claim: &mut response_claim,
            },
        )
        .await;
        assert_eq!(outcome.relay_ok, previously_sent, "{case}");
        assert_eq!(outcome.direct_send_delivered, previously_sent, "{case}");
        assert_eq!(
            outcome.external_input_lease_consumed_by_relay, previously_sent,
            "{case}"
        );
        assert_eq!(visible, previously_sent, "{case}");
        assert_eq!(present, previously_sent, "{case}");
        assert!(
            !restored && placeholder.is_none() && response_claim.is_none(),
            "{case}"
        );
        if case == "identity" {
            let row = task_delivery::claim_existing_task_response_delivery(
                None,
                channel,
                "claude",
                &session,
                &turn_key,
                task_delivery::ResponseDeliveryOwner::Watcher,
            )
            .await;
            assert!(
                matches!(row, Ok(Some(_))),
                "the watcher owned the response: {row:?}"
            );
            assert!(
                retry,
                "a failed identity lookup keeps the frontier for a retry"
            );
        }
        let shown = recorder.contents();
        assert!(!shown.iter().any(|c| c.contains(BODY)), "{case}: {shown:?}");
        check.assert_settled();
        assert_eq!(check.adoption(), Adoption::Pending, "{case}");
    }
}

#[tokio::test]
async fn watcher_task_response_posts_only_without_confirmed_tui_runtime() {
    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::watcher_task_response_posts_only_without_confirmed_tui_runtime"
    )) {
        return;
    }

    use crate::services::discord::outbound::raw_output::tests as recording;
    use crate::services::legacy_body_census::request_context::census_scope;
    use serde_json::{Value, json};
    let temp = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(temp.path());
    let shared = crate::services::discord::make_shared_data_for_tests();
    let log = recording::journal().await;
    let cases = [
        (ProviderKind::Claude, ClaudeTui, false, false),
        (ProviderKind::Claude, ClaudeTui, true, false),
        (ProviderKind::Codex, CodexTui, false, false),
        (ProviderKind::Codex, CodexTui, true, false),
        (ProviderKind::Claude, ProcessBackend, true, true),
    ];
    for (index, (provider, runtime, chunks, should_post)) in cases.into_iter().enumerate() {
        let channel = 4_325_415 + index as u64;
        let session = format!("AgentDesk-{}-census-task-{channel}", provider.as_str());
        let jsonl = temp.path().join(format!("census-task-{channel}.jsonl"));
        let _tui = (!should_post)
            .then(|| test_override::bind_tui_session(&session, runtime, &jsonl.to_string_lossy()));
        let candidates = [(channel, runtime)];
        let _candidate =
            test_override::force_candidates(if should_post { &[] } else { &candidates });
        let body = if chunks {
            "watcher response line\n".repeat(100)
        } else {
            "watcher answer".into()
        };
        let context = task_delivery::TaskNotificationContext::from_stream_json(&json!({
            "type":"system", "subtype":"task_notification", "task_id":format!("census-{channel}"),
            "status":"completed", "summary":"notice-watcher", "task_notification_kind":"background"
        }), &crate::services::session_backend::StreamLineState::new()).unwrap();
        let turn_key = task_delivery::durable_response_turn_key(
            channel,
            provider.as_str(),
            &session,
            channel + 1,
            "2026-11-04T00:00:00Z",
            Some(0),
            4300,
            &body,
        );
        let mut row = crate::services::discord::inflight::InflightTurnState::new(
            provider.clone(),
            channel,
            None,
            1,
            channel + 1,
            0,
            "prompt".into(),
            None,
            Some(session.clone()),
            Some(jsonl.to_string_lossy().into_owned()),
            None,
            0,
        );
        row.runtime_kind = Some(runtime);
        crate::services::discord::inflight::save_inflight_state(&row).unwrap();
        let row = crate::services::discord::inflight::load_inflight_state(&provider, channel)
            .expect("saved runtime evidence");
        let check = (!should_post).then(|| BodyCheck::watch(channel, &body));
        let mock = recording::Mock::start((0..32).map(|n| recording::reply("200 OK", &[], &json!({
            "id":(930000+n).to_string(),"username":"bot","discriminator":"0001","avatar":null,"bot":true,
            "channel_id":channel.to_string(),"content":"answer", "author":{"id":"42","username":"bot","discriminator":"0001","avatar":null},
            "timestamp":"2026-11-04T00:00:00+00:00","edited_timestamp":null,"tts":false,"mention_everyone":false,
            "mentions":[],"mention_roles":[],"attachments":[],"embeds":[],"pinned":false,"type":0
        }).to_string())).collect()).await;
        let http = Arc::new(recording::client(&mock));
        let (mut placeholder, mut restored, mut last_edit) = (None, false, String::new());
        let (mut retry, mut visible, mut present, mut response_claim) = (false, false, false, None);
        let blocker = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(log.with_file_name("writer.lock"))
            .unwrap();
        blocker.lock().unwrap();
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            census_scope(
                Some(json!({
                    "output_class":"LegacyBody", "body_owner":"Legacy"
                })),
                Box::pin(apply_watcher_task_response(
                    &http,
                    &shared,
                    &provider,
                    ChannelId::new(channel),
                    &session,
                    TaskNotificationKind::Background,
                    Some(&context),
                    &turn_key,
                    Some("2026-11-04T00:00:00Z"),
                    Some(0),
                    4300,
                    &body,
                    true,
                    WatcherTaskResponseLocals {
                        inflight: Some(&row),
                        census_source:
                            crate::services::discord::outbound::body_census::BodySource::from_state(
                                &row,
                            ),
                        placeholder_msg_id: &mut placeholder,
                        placeholder_from_restored_inflight: &mut restored,
                        last_edit_text: &mut last_edit,
                        retry_terminal_delivery_from_offset: &mut retry,
                        tui_direct_anchor_terminal_body_visible: &mut visible,
                        tui_direct_anchor_or_lease_present_for_lifecycle: &mut present,
                        task_response_claim: &mut response_claim,
                    },
                )),
            ),
        )
        .await
        .expect("watcher task card and body must not await the journal writer");
        blocker.unlock().unwrap();
        recording::flushed().await;
        let wire: Vec<_> = mock
            .requests()
            .into_iter()
            .filter(|(_, body)| !body.is_empty())
            .collect();
        assert_eq!(
            wire.iter()
                .filter(|(_, body)| String::from_utf8_lossy(body).contains("notice-watcher"))
                .count(),
            1,
            "one notice card"
        );
        let body_wire = wire.len() - 1;
        if should_post {
            assert!(body_wire >= 2, "{runtime:?}: {wire:?}");
        } else {
            assert_eq!(body_wire, 0, "{runtime:?}, multi-chunk={chunks}: W01g POST");
        }
        assert_eq!(outcome.relay_ok, should_post);
        assert_eq!(outcome.direct_send_delivered, should_post);
        assert_eq!(outcome.external_input_lease_consumed_by_relay, should_post);
        assert_eq!(visible, should_post);
        assert_eq!(present, should_post);
        assert_eq!(response_claim.is_some(), should_post);
        assert!(!retry);
        let rows: Vec<Value> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|r| r["kind"] == "target" && r["channel"] == channel)
            .collect();
        assert_eq!(
            rows.len(),
            2 * body_wire,
            "only body POSTs, including later chunks, are counted: {rows:?}"
        );
        assert!(
            rows.iter().all(|r| r["census"]["site"] == "W01g"
                && r["census"]["binding_mode"] == "NON_TUI"
                && r["census"]["output_class"] == "LegacyBody"),
            "actual saved source and W01g must survive every POST: {rows:?}"
        );
        if !should_post {
            let response = task_delivery::claim_existing_task_response_delivery(
                None,
                channel,
                provider.as_str(),
                &session,
                &turn_key,
                task_delivery::ResponseDeliveryOwner::Sink,
            )
            .await
            .unwrap();
            assert!(
                response.is_none(),
                "a retired send must leave no response claim"
            );
        }
        if let Some(check) = check {
            check.assert_settled();
            assert_eq!(check.adoption(), Adoption::Pending);
        }
    }
}

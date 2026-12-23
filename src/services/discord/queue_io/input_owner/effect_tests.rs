use super::*;
use crate::services::claude_tui::busy_inject;
use crate::services::turn_orchestrator::ChannelMailboxRegistry;
use serde_json::json;

#[test]
fn a_held_original_outlives_its_due_and_a_turn_wait_ends_its_episode() {
    use crate::services::discord::queue_io::v2_cold_fixture_test_support::v2_cold_fixture;
    let root = crate::config::TestRuntimeRootGuard::new();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let channel = 8_459_231;
    let _switch = owner_input::force_pre_key_hold_for_test(channel);
    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(channel));
    let attempt = |nonce: String| {
        json!({"nonce":nonce,"provider":"claude",
               "target":{"host":"herdr","owner":"fixture","root":"/test","execution_nonce":"boot"},
               "source":{"kind":"pre_source","expected_session_id":null,
                         "expected_transcript":null,"binding_watermark":null}})
    };
    const WINDOW: &str = "preparation window ended";
    let rows: [(u64, &str, Cause, fn(NoKey) -> Completion, usize); 4] = [
        (1_000, WINDOW, Cause::Other, Completion::Refused, 1),
        (700_000, WINDOW, Cause::Other, Completion::Refused, 1),
        (700_001, MODAL, Cause::Modal, Completion::Held, 0),
        (700_002, WINDOW, Cause::Other, Completion::Refused, 1),
    ];
    runtime.block_on(async {
        let path = root.path().join(format!("effect-{channel}.json"));
        let first = attempt("first".into());
        v2_cold_fixture(&mailbox, path, first, "fixture original".into(), channel)
            .await
            .unwrap();
        for (row, (now, reason, cause, leaf, holds)) in rows.into_iter().enumerate() {
            if row == 3 {
                let granted =
                    super::super::drive::grant_stalled_for_tests(mailbox.clone(), channel);
                assert!(granted.await.is_some(), "the held front is granted again");
            }
            if row > 0 {
                let attempt = attempt(format!("retry-{row}"));
                let reserved = mailbox.v2_request(move |slot| {
                    let owner = slot.as_mut().ok_or("owner absent")?;
                    let payload =
                        json!({"frame":"fixture original","digest":"fixture","attribution":{}});
                    let attempt = serde_json::from_value(attempt).map_err(|e| e.to_string())?;
                    let payload = serde_json::from_value(payload).map_err(|e| e.to_string())?;
                    owner.reserve(attempt, payload).map(drop)
                });
                reserved.await.unwrap();
            }
            let leaf: Leaf = Box::new(move |_| {
                owner_input::vetoed(reason);
                Ok(leaf(NoKey::new(cause, reason)))
            });
            run(&mailbox, Arc::new(move || now), leaf).await.unwrap();
            let state = mailbox.v2_request(|slot| slot.as_ref().unwrap().json());
            let state = state.await.unwrap();
            assert_eq!(state["items"][0]["text"], "fixture original", "row {row}");
            let held = state["readiness_holds"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            assert_eq!(held.len(), holds, "row {row}: {state}");
            if reason == MODAL {
                // A person's screen ended the episode: no delay notice is due or claimed after it.
                let claimed = mailbox.v2_request(|slot| {
                    let owner = slot.as_mut().ok_or("owner absent")?;
                    let due = owner.hold_notice_due();
                    let early = owner.claim_hold_notice(31_000)?;
                    Ok((due, early, owner.claim_hold_notice(900_000)?))
                });
                assert_eq!(claimed.await.unwrap(), (None, None, None), "row {row}");
            }
            let Some(hold) = held.first() else { continue };
            match row {
                3 => assert_eq!(hold["cause"], "first_attempt", "counted from its grant"),
                _ => assert_eq!(hold["started_at_ms"], 1_000, "row {row}: the first clock"),
            }
        }
    });
}

#[test]
fn send_proof_and_hold_are_independent_of_display_text() {
    use super::super::ingress::Hold;
    use super::super::refusal::Refusal;

    for detail in [
        "writer guard",
        "modal or TurnChanged mentioned by the writer guard",
    ] {
        let error = Completion::NotSent(NoKey::new(Cause::WriterBusy, detail))
            .for_handoff()
            .unwrap_err();
        assert!(error.proof().surely_unsent());
        assert_eq!(
            Hold::from_refusal(error.proof()),
            Some(Hold::ScreenContention)
        );
        assert_eq!(error.as_str(), format!("NotSent({detail:?})"));
    }

    let detail = "NotSent(\"Modal\")";
    let uncertain = Completion::WriteUncertain(detail.into())
        .for_handoff()
        .unwrap_err();
    assert_eq!(uncertain.proof(), Refusal::Unknown);
    assert_eq!(Hold::from_refusal(uncertain.proof()), None);
    assert_eq!(Failure::from(detail).proof(), Refusal::Unknown);
}

#[test]
fn claude_busy_waiting_for_the_modal_uses_the_dialog_hold() {
    use super::super::ingress::Hold;
    use crate::services::claude_tui::host_input::{BusyOperation, InputRefusal, InputTarget};
    use crate::services::claude_tui::readiness::WaitCause;

    let operation = BusyOperation::new_for_test(
        InputTarget::Refused(InputRefusal::Waits(WaitCause::Modal)),
        std::path::PathBuf::new(),
        &busy_inject::TIMING,
        false,
        Arc::new(crate::services::provider::CancelToken::new()),
        None,
    )
    .unwrap();
    let leaf = BusyClaude {
        operation,
        probe_guard: None,
        session: "busy-dialog".into(),
        transcript: std::path::PathBuf::new(),
        channel: 8_459_232,
        source: "discord".into(),
        author: "7".into(),
        name: "tester".into(),
        nonce: "busy-dialog".into(),
        text: "input".into(),
    }
    .leaf();
    let frame = busy_inject::frame("discord", "7", "tester", "busy-dialog", "input");
    let refusal = leaf(frame).unwrap().for_handoff().unwrap_err();
    assert_eq!(Hold::from_refusal(refusal.proof()), Some(Hold::Dialog));
    assert_eq!(
        refusal.as_str(),
        "NotSent(\"input_target_refused: Waits(Modal)\")"
    );
}

#[test]
fn an_error_description_cannot_grant_or_change_send_proof() {
    use super::super::ingress::Hold;
    use super::super::refusal::Refusal;

    for detail in ["owner_start_failed", "a detail with a nul: \0"] {
        let wire = format!("NotSent({detail:?})");
        let proved = Failure::before_key(wire.clone());
        assert!(proved.proof().surely_unsent());
        assert_eq!(proved.as_str(), wire);
        assert_eq!(Failure::from(wire).proof(), Refusal::Unknown);
    }

    let dialog = Failure::veto(NoKey::new(Cause::Dialog, "unrelated display text"));
    assert_eq!(Hold::from_refusal(dialog.proof()), Some(Hold::Dialog));
    let opaque = Failure::before_key("input_target_refused: Waits(Modal)");
    assert_eq!(Hold::from_refusal(opaque.proof()), None);
}

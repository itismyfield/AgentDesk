use super::*;
use crate::services::codex_tui::execution_end::attempt;
use crate::services::tui_o::store::codex_end::EndStore;
use crate::services::tui_prompt_dedupe::{binding_context, hosted_source};

#[test]
fn codex_herdr_clear_keeps_the_exact_end_and_ticket_across_repeated_clear_pg() {
    in_child(
        concat!(
            module_path!(),
            "::codex_herdr_clear_keeps_the_exact_end_and_ticket_across_repeated_clear_pg"
        ),
        |rig, _| Box::pin(clear_then_launch(rig, false)),
    );
}

#[test]
fn codex_herdr_clear_with_lost_source_warns_and_still_starts_fresh_pg() {
    in_child(
        concat!(
            module_path!(),
            "::codex_herdr_clear_with_lost_source_warns_and_still_starts_fresh_pg"
        ),
        |rig, _| Box::pin(clear_then_launch(rig, true)),
    );
}

async fn clear_then_launch(rig: herdr::P11TerminationRig, lose_source: bool) {
    let (run, context, sessions) = Terminating::launch_codex(&rig).await;
    let old_session = uuid::Uuid::new_v4().to_string();
    let old_path = rollout(&sessions, &old_session);
    let old_source = own_source(&run, &context, &old_session, &old_path).await;
    let exact_source = || {
        hosted_source::capture(
            "codex",
            &run.logical,
            CHANNEL_ID,
            &old_path,
            Some(&old_session),
        )
    };
    let pin = exact_source().expect("the bound execution has a readable strict source");
    assert_eq!(pin.execution_nonce, herdr::EXECUTION);
    assert_eq!(pin.source, old_source);
    let prepared = binding_context::execution_context("codex", herdr::EXECUTION).unwrap();
    assert_eq!(
        prepared.host.as_deref(),
        Some(run.location.execution_node.as_str())
    );
    seed_selectors(&run, &old_session).await;
    if lose_source {
        std::fs::rename(&old_path, old_path.with_extension("unavailable")).unwrap();
        assert!(
            exact_source().is_none(),
            "the bound native source became unavailable"
        );
    }
    let ends = || EndStore::Herdr.read(&root(), CHANNEL_ID).unwrap();
    assert!(ends().is_empty());

    // Leave the attempt alive as it would be while the reply reader is still unwinding.
    let reading = attempt::begin(Some(CHANNEL_ID), Some(&run.logical));
    reading.finish_spawn();
    let first = clear_exact(&run, &rig).await;

    if lose_source {
        assert!(ends().is_empty());
        assert!(first.warning().is_some(), "{first:?}");
    } else {
        let records = ends();
        let [end] = records.as_slice() else {
            panic!("expected one exact End: {records:?}");
        };
        assert_eq!(end.execution_nonce, herdr::EXECUTION);
        assert_eq!(end.source, old_source);
        assert!(end.successor.is_none());
        assert_eq!(first.warning(), None, "{first:?}");
        let second = clear_report_for(&run).await;
        assert_eq!(second.warning(), None, "{second:?}");
        assert_eq!(rig.writes().len(), 1);
        assert_eq!(ends(), records);
        assert_eq!(
            attempt::ticket(CHANNEL_ID, &run.logical),
            Some(end.end_id.clone())
        );
    }
    drop(reading);
    launch_fresh(&run, &sessions).await;
    run.finish().await;
}

async fn launch_fresh(run: &Terminating, sessions: &Path) {
    let (selector, _) = selectors(run).await;
    let mut launch = run.launch(selector.clone(), Some(sessions.to_path_buf()));
    launch.resume = selector.is_some();
    let cwd = root().join("fresh-cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    let prepare = |_: &PreparedIncarnation| {
        Ok(HerdrLaunchCommand {
            cwd,
            command: "codex".into(),
        })
    };
    let result =
        launch_herdr_session(&run.pool, launch, prepare, Arc::new(Successor("codex"))).await;
    let Ok(HerdrLaunchOutcome::Launched {
        execution_nonce,
        evidence: Ok(()),
        ..
    }) = result
    else {
        panic!("the first launch after retirement must proceed: {result:?}");
    };
    assert_ne!(execution_nonce, herdr::EXECUTION);
    let context = binding_context::execution_context("codex", &execution_nonce).unwrap();
    assert_eq!(context.launch_mode, "fresh");
    assert_eq!(context.expected_native_session_id, None);
    assert_eq!(
        herdr::row(&run.pool, &run.session_key).await,
        Some((herdr::HostedState::Pending, execution_nonce))
    );
}

use super::*;
use crate::services::tui_prompt_dedupe::binding_context::{BindingContext, PreparedIncarnation};
use crate::services::tui_prompt_dedupe::binding_events as p5;

#[path = "notice_context_tests.rs"]
mod context_tests;

fn launch(c: &Case, resume: bool, native: &str) -> PreparedIncarnation {
    let prepared = if resume {
        PreparedIncarnation::prepare_at(
            "claude",
            &c.logical,
            Some(CHANNEL),
            Some(native),
            true,
            None,
        )
        .unwrap()
    } else {
        PreparedIncarnation::create(BindingContext {
            schema: 1,
            provider: "claude".into(),
            created_at: chrono::Utc::now(),
            execution_nonce: OWNER_NONCE.into(),
            tmux_session: c.logical.clone(),
            channel_id: Some(CHANNEL),
            owner_runtime_root: crate::services::tmux_common::current_tmux_owner_marker(),
            host: None,
            expected_native_session_id: Some(native.into()),
            launch_mode: "fresh".into(),
            provider_root: None,
            first_prompt_digest: None,
            source_policy: None,
            resume_start: None,
        })
        .unwrap()
    };
    std::fs::write(
        crate::services::tmux_common::session_temp_path(&c.logical, "spawn_nonce"),
        &prepared.context.execution_nonce,
    )
    .unwrap();
    let proposal = p5::Proposal {
        channel_id: CHANNEL,
        provider: "claude",
        tmux_session: &c.logical,
        session_id: Some(&c.source.session_id),
        path: c.path.to_str().unwrap(),
        replaced: None,
        cause: p5::CauseSource::Launch,
        hook: None,
    };
    assert_eq!(
        p5::record_verified(&proposal, &c.source).unwrap(),
        p5::Committed::Unchanged,
        "a tmux launch/resume of the same source keeps its attachment binding"
    );
    assert_eq!(p5::records_strict(CHANNEL).unwrap().unwrap().len(), 1);
    prepared
}

fn register_current(c: &Case, frame: &str) -> Value {
    let target =
        crate::services::claude_tui::owner_input::created_tmux_target("claude", &c.logical)
            .unwrap();
    let mut key = registration(&c.path, &c.logical, OWNER_NONCE, 8821, false);
    key["attempt"]["nonce"] = "notice-attempt".into();
    key["attempt"]["target"] = target;
    key["attempt"]["source"]["offset"] = std::fs::metadata(&c.path).unwrap().len().into();
    history::v2::Registry::runtime()
        .unwrap()
        .prepare(NAMESPACE, &registered_input(&key, frame))
        .unwrap();
    key
}

#[tokio::test(start_paused = true)]
async fn notice_owner_resume_of_other_source_cannot_exclude_this_source() {
    let c = Case::new("other-source-resume");
    launch(&c, false, "native");
    let mut actor = c.open();
    c.run(&mut actor).await;
    launch(&c, true, "other-native");
    let frame = c.frame();
    register_current(&c, &frame);
    c.input("foreign-resume", &frame);
    c.run(&mut actor).await;
    assert!(
        actor
            .writer_mut_for_test()
            .store()
            .ledger()
            .excluded(&input_key("foreign-resume"))
            .is_none()
    );
    assert_eq!(c.notices(), 0);
    assert_eq!(actor.notice_debt_extra_for_test(), 1);
}

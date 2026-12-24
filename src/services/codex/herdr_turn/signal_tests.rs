use super::*;
use crate::services::claude::herdr_turn::input_held;
use crate::services::claude_tui::hook_server::HookEventKind;
use crate::services::codex_tui::readiness::note_hook;
use crate::services::herdr_admission::{Admission, force_for_test};
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, IdleCodex};
use crate::services::tui_prompt_dedupe::binding_context::execution_context;

pub(super) fn ask_permission(idle: &IdleCodex) {
    let context = execution_context("codex", &idle.row.execution_nonce).unwrap();
    note_hook(
        true,
        "codex",
        &HookEventKind::PermissionRequest,
        &serde_json::json!({"turn_id": "asking", "transcript_path": idle.rollout}),
        Some(&context),
        Some(chrono::Utc::now()),
    );
}

#[test]
fn a_followup_is_typed_only_outside_an_approval_and_held_until_recorded() {
    const PROMPT: &str = "[User: 시험 (ID: 7)] next question";
    let mut seen = Vec::new();
    for (title, asked) in [
        ("[ ! ] Action Required | work", false),
        ("[ . ] Action Required | work", false),
        ("⠋ work", true),
        ("work", false),
    ] {
        let rig = HerdrRig::start();
        let idle = rig.idle_codex();
        let _registry = rig.registry_on_this_thread();
        let _admission = force_for_test(Admission::new(
            true,
            Some(idle.root.path().join("absent-admission-stop")),
        ));
        rig.show_titles(&[Some(title)]);
        if asked {
            ask_permission(&idle);
        }
        let nonce = idle.row.execution_nonce.as_str();
        let written = followup_write(
            &idle.row.owner.logical_key,
            nonce,
            None,
            (
                &idle.rollout,
                std::fs::metadata(&idle.rollout).unwrap().len(),
            ),
            &gate(&idle.row).unwrap(),
            (PROMPT, &plan_prompt_submit(PROMPT).unwrap()),
        );
        seen.push((written.is_ok(), rig.sends().len(), input_held(nonce)));
    }
    let refused = || (false, 0usize, Ok::<bool, String>(false));
    assert_eq!(seen, [refused(), refused(), refused(), (true, 2, Ok(true))]);
}

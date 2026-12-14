use adk_runtime::services::provider::ProviderKind;
use agentdesk::router_test_support::{
    GoalCommandKind, GoalLifecycleCommand, PreAdmissionRoute, route_pre_admission,
};

const NO_RESET: (bool, bool) = (false, false);

fn cont() -> PreAdmissionRoute {
    PreAdmissionRoute::Continue(GoalCommandKind::NotGoal)
}

fn codex(text: &str) -> PreAdmissionRoute {
    route_pre_admission(&ProviderKind::Codex, Some(true), NO_RESET, false, text)
}

/// (f1) S3-1..S3-3, S3-6..S3-10, S3-15, S3-30..S3-32: the #5660 P1-1 guard
/// sits below the lifecycle branch and above the control registry, so
/// `/goal clear` keeps its side effects while an attachment-carrying
/// `/model` or unsupported control falls back to a provider turn.
#[test]
fn route_branch_table_is_pinned() {
    let chained = PreAdmissionRoute::Continue(GoalCommandKind::ChainedStart);
    let fresh = PreAdmissionRoute::Continue(GoalCommandKind::FreshStart);
    let clear = PreAdmissionRoute::GoalLifecycle(GoalLifecycleCommand::Clear);
    let model = |args: &str| PreAdmissionRoute::LocalControl {
        name: "/model".to_string(),
        args: args.to_string(),
    };
    let reject = |raw: &str| PreAdmissionRoute::RejectControl {
        raw_name: raw.to_string(),
    };
    let carried =
        |text: &str| route_pre_admission(&ProviderKind::Codex, Some(true), NO_RESET, true, text);
    assert_eq!(codex("/goal 작업"), chained);
    assert_eq!(codex("/goal --fresh 작업"), fresh);
    assert_eq!(codex("/goal clear"), clear);
    assert_eq!(codex("/model"), model(""));
    assert_eq!(codex("/model gpt-5.6-codex"), model("gpt-5.6-codex"));
    assert_eq!(codex("/tmp 용량을 설명해줘"), cont());
    assert_eq!(codex("/model\n실제 요청"), cont());
    assert_eq!(codex("/frobnicate"), reject("/frobnicate"));
    assert_eq!(carried("/model"), cont());
    assert_eq!(carried("/frobnicate"), cont());
    assert_eq!(carried("/goal clear"), clear);
}

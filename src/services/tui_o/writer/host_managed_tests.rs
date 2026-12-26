use super::*;
use crate::services::tui_o::writer::host::{ManagedWriterHandle, start_managed};

#[path = "restart_replay_host_tests.rs"]
mod restart_replay;

fn managed(
    harness: &Harness,
    io: &Arc<TestIo>,
    ready: &Arc<Readiness>,
) -> Vec<ManagedWriterHandle> {
    p5::set_test_root(Some(harness._runtime.path()));
    let parts = || HostParts {
        io: Arc::clone(io),
        runtime_root: Some(root(harness)),
        gate: Arc::clone(&harness.gate),
        readiness: Arc::clone(ready),
    };
    start_managed(
        ShadowProvider::Claude,
        true,
        cutover::boot_ownership(),
        parts,
    )
}

#[tokio::test(flavor = "current_thread")]
async fn aborted_writer_reservation_is_terminal_for_intake() {
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
    use crate::services::cluster::intake_router_hook::TransientIntake;
    use crate::services::codex_tui::canary::CANARY_CHANNEL;
    use crate::services::tui_o::{cutover, ownership, writer::host};
    use cutover::intake_route::{IntakeRoute, classify_input_placement};

    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::aborted_writer_reservation_is_terminal_for_intake"
    )) {
        return;
    }
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let kinds = [
        ("claude", 73_369_551, ClaudeTui),
        ("codex", CANARY_CHANNEL, CodexTui),
    ];
    let channels = serde_json::to_string(&kinds.map(|(_, channel, kind)| (channel, kind))).unwrap();
    let _channels = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        cutover::test_override::CHANNELS_ENV,
        channels.as_ref(),
    );
    for (provider, channel, kind) in kinds {
        let _selected = cutover::test_override::force_channels(&[(channel, kind)]);
        ownership::gate(provider).acquired();
        host::after_actor_abort_for_test(
            channel,
            async {
                assert_eq!(
                    classify_input_placement(provider, channel).await,
                    Err(TransientIntake::WriterStarting),
                    "{provider}"
                );
            },
            async {
                assert!(host::process_readiness().is_hosted(channel));
                assert!(cutover::intake_route::startup_failed(provider, channel));
                assert!(matches!(
                    classify_input_placement(provider, channel).await,
                    Ok(IntakeRoute::Hold(_))
                ));
            },
        )
        .await;
    }
}

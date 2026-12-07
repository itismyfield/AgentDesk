//! A managed writer stops with its actor and admitted POST joined, and only then frees its channel
//! for the next writer.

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
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::cluster::intake_router_hook::TransientIntake;
    use crate::services::tui_o::{cutover, ownership, writer::host};
    use cutover::intake_route::{IntakeRoute, classify_input_placement};

    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::aborted_writer_reservation_is_terminal_for_intake"
    )) {
        return;
    }
    let channel = 73_369_551;
    let _selected = cutover::test_override::force_channels(&[(channel, ClaudeTui)]);
    ownership::gate("claude").acquired();
    host::after_actor_abort_for_test(
        channel,
        async {
            assert!(host::channel_starting(channel));
            assert_eq!(
                classify_input_placement("claude", channel).await,
                Err(TransientIntake::WriterStarting)
            );
        },
        async {
            assert!(host::process_readiness().is_hosted(channel));
            assert!(!host::channel_starting(channel));
            assert!(cutover::intake_route::startup_failed("claude", channel));
            assert!(matches!(
                classify_input_placement("claude", channel).await,
                Ok(IntakeRoute::Hold(_))
            ));
        },
    )
    .await;
}

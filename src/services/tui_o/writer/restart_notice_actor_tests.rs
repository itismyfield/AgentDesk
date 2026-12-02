use crate::services::tui_o::shadow::ShadowProvider;
use crate::services::tui_o::store::restart_notice::{self, Intent};
use crate::services::tui_o::writer::restart_notice::TEXT;
use crate::services::tui_o::writer::test_support::{halt, polls, row, spawn_with};

use super::owned_source;

#[tokio::test(start_paused = true)]
async fn the_actor_posts_a_recorded_restart_notice_once_across_a_restart() {
    let channel = 960_125_803;
    let (harness, _, _, bindings) = owned_source(channel, &row("m0", "before"));
    let root = harness._runtime.path().to_path_buf();
    let intent = Intent::exact(channel, ShadowProvider::Claude, Some("cut-turn"), 4).unwrap();
    for boot in 0..2 {
        restart_notice::record(&root, &intent).unwrap();
        restart_notice::record(&root, &intent).unwrap();
        let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
        polls(3).await;
        halt(stop, task).await;
        assert_eq!(harness.port.posts(), [TEXT], "boot {boot}");
        assert!(restart_notice::pending(&root, channel).is_empty());
    }
}

//! A recorded restart notice through the running actor: posted once, not again after a restart.
use super::*;
use crate::services::tui_o::store::restart_notice::RESTART_CUT_TEXT as TEXT;
use crate::services::tui_o::store::restart_notice::{self, Intent};

#[tokio::test(start_paused = true)]
async fn the_actor_posts_a_recorded_restart_notice_once_across_a_restart() {
    let (harness, _, _) = switched_over(&row("m0", "before"));
    harness.gate.acquired();
    let root = harness._runtime.path().to_path_buf();
    let intent = Intent::exact(CHANNEL, ShadowProvider::Claude, Some("cut-turn"), 4).unwrap();
    for boot in 0..2 {
        restart_notice::record(&root, &intent).unwrap();
        restart_notice::record(&root, &intent).unwrap();
        let (stop, task) = spawn(harness.writer());
        polls(3).await;
        halt(stop, task).await;
        assert_eq!(harness.port.posts(), [TEXT], "boot {boot}");
        assert!(restart_notice::pending(&root, CHANNEL).is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn a_legacy_unhanded_intent_can_only_post_after_exact_handoff() {
    let (harness, _, _) = switched_over(&row("m0", "before"));
    harness.gate.acquired();
    let root = harness._runtime.path();
    let intent = Intent::exact(CHANNEL, ShadowProvider::Claude, Some("exact-gap"), 4).unwrap();
    let slot = root.join("o_restart_notices").join(CHANNEL.to_string());
    std::fs::create_dir_all(&slot).unwrap();
    std::fs::write(
        slot.join(format!("{}.json", intent.key())),
        serde_json::to_vec(&intent).unwrap(),
    )
    .unwrap();
    let (stop, task) = spawn(harness.writer());
    polls(3).await;
    assert!(harness.port.posts().is_empty());
    restart_notice::record(root, &restart_notice::at_home(&intent, None, true)).unwrap();
    polls(3).await;
    halt(stop, task).await;
    assert_eq!(
        harness.port.posts(),
        ["⚠️ 종료된 턴의 출력 일부를 전달하지 못했습니다."]
    );
    restart_notice::record(root, &intent).unwrap();
    let (stop, task) = spawn(harness.writer());
    polls(3).await;
    halt(stop, task).await;
    assert_eq!(harness.port.posts().len(), 1);
    assert!(restart_notice::pending(root, CHANNEL).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_notice_copied_from_another_home_cannot_authorize_a_post() {
    let (harness, _, _) = switched_over(&row("m0", "before"));
    harness.gate.acquired();
    let root = harness._runtime.path();
    let intent = Intent::exact(CHANNEL, ShadowProvider::Claude, Some("other-home"), 4).unwrap();
    let from_old_home = restart_notice::at_home(&intent, Some("old-home".into()), true);
    restart_notice::record(root, &from_old_home).unwrap();
    let (stop, task) = spawn(harness.writer());
    polls(3).await;
    halt(stop, task).await;
    assert!(harness.port.posts().is_empty());
    assert_eq!(restart_notice::pending(root, CHANNEL), [intent]);
}

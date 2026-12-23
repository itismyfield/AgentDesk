use std::time::Duration;

use super::world::{PASSED, World, headless, reasons, thread};
use super::*;
use crate::services::discord::pg_wakeup::FALLBACK;

const SOON: Duration = Duration::from_secs(1);

#[tokio::test]
async fn an_item_moves_from_making_to_verifying_on_its_own_pg() {
    let mut world = World::open().await;
    let server = world.serve(FALLBACK);
    for (project, writer) in [("thread", thread()), ("headless", headless())] {
        world.project(project, writer).await;
        world.add(project, project, "초안").await;
    }
    let turn = world.turn().await;
    assert_eq!(turn.channel, 5000);
    world.write(&turn).await;
    for project in ["thread", "headless"] {
        assert_eq!(world.steps(project, project).await, PASSED);
    }
    assert!(world.quiet());
    let lane = world.called("lane-headless", 1).await;
    assert_eq!(
        (&lane[0]["mode"], &lane[0]["assignment"]["effort"]),
        (&json!("run"), &json!("max"))
    );
    world.close(server).await;
}

#[tokio::test]
async fn a_restart_never_starts_the_same_run_twice_pg() {
    let mut world = World::open().await;
    let hold = world.hold("land-fix");
    world.project("code", thread()).await;
    world.add("code", "fix", "초안").await;

    world.stalled = true;
    let killed = world.serve(FALLBACK);
    let handed = world.turn().await;
    drop(killed);
    world.stalled = false;
    let killed = world.serve(FALLBACK);
    let turn = world.turn().await;
    assert_eq!(
        (&turn.origin, turn.channel),
        (&handed.origin, handed.channel)
    );
    let started = |run: &Value| run["state"] == "started";
    world.until(&turn.run(), "run", started).await;
    drop(killed);

    let killed = world.serve(SOON);
    world.pass("code", "first-probe").await;
    world.write(&turn).await;
    world.called("land-fix", 1).await;
    drop(killed);

    let server = world.serve(SOON);
    world.pass("code", "second-probe").await;
    world.called("land-fix", 1).await;
    std::fs::remove_file(hold).unwrap();
    assert_eq!(world.steps("code", "fix").await, PASSED);
    let calls = world.called("land-fix", 2).await;
    let resumed: Vec<_> = calls.iter().map(|by| &by["runs"][0]["resume"]).collect();
    assert_eq!(resumed, [false, true]);
    world.close(server).await;
}

#[tokio::test]
async fn the_reason_a_check_failed_reaches_the_next_attempt_pg() {
    const WHY: &str = "제목이 빠졌습니다";
    let mut world = World::open().await;
    let server = world.serve(FALLBACK);
    for (project, writer) in [("thread", thread()), ("headless", headless())] {
        world.project(project, writer).await;
        world.add(project, project, "제목").await;
    }
    let first = world.turn().await;
    assert!(reasons(&world.write(&first).await).is_empty());
    let second = world.turn().await;
    assert_ne!(second.origin, first.origin);
    assert_eq!(second.channel, first.channel);
    let work = world.write(&second).await;
    assert_eq!(reasons(&work), [WHY]);
    assert_eq!(
        work["previous"]["outputs"][0]["outputs"]["doc"]["value"]["text"],
        "초안"
    );
    let missed = [
        "make rejected",
        "check passed",
        "land passed",
        "verify failed",
    ];
    for project in ["thread", "headless"] {
        let steps = world.steps(project, project).await;
        assert_eq!(steps, [missed, PASSED].concat());
    }
    let lane = world.called("lane-headless", 2).await;
    let given: Vec<_> = lane.iter().map(|by| reasons(&by["runs"][0])).collect();
    assert_eq!(given, [vec![], vec![WHY]]);
    world.close(server).await;
}

#[tokio::test]
async fn a_closed_issue_starts_over_when_it_is_opened_again_pg() {
    const WHY: &str = "아직 눌리지 않습니다";
    let mut world = World::open().await;
    world.project("code", thread()).await;
    world.sync("OPEN", "", "").await;
    world.status("code", "issue-7", "ready").await;
    world.sync("CLOSED", "ClosedEvent", "").await;
    world.status("code", "issue-7", "cancelled").await;
    let server = world.serve(FALLBACK);
    world.sync("OPEN", "ReopenedEvent", "").await;
    let turn = world.turn().await;
    world.write(&turn).await;
    assert_eq!(world.steps("code", "issue-7").await, PASSED);
    world.sync("CLOSED", "ClosedEvent", "").await;
    world.status("code", "issue-7", "done").await;
    assert!(world.quiet());

    world.sync("OPEN", "ReopenedEvent", WHY).await;
    let turn = world.turn().await;
    let given = world.write(&turn).await;
    assert!(reasons(&given)[0].ends_with(WHY), "{given}");
    let again = world.steps("code", "issue-7").await;
    assert_eq!(again[1..], [&PASSED[1..], &PASSED[..]].concat());
    world.close(server).await;
}

//! A restart-cut episode's notice posts at most once across repeat records, lost ACKs,
//! history misses and reboots; only a decisive answer closes it as delivered.

use super::*;
use crate::services::tui_o::store::restart_notice::{self, Intent};
use crate::services::tui_o::writer::restart_notice::{Delivery, Notice, TEXT, unit_key};

fn intent() -> Intent {
    Intent::exact(CHANNEL, ShadowProvider::Claude, Some("cut-turn"), 4).unwrap()
}

fn fixture() -> Harness {
    let harness = Harness::new();
    harness.gate.acquired();
    harness
}

fn root(harness: &Harness) -> &std::path::Path {
    harness._runtime.path()
}

/// A second boot records the same episode again and delivers with a fresh writer.
async fn reboot(harness: &Harness) {
    restart_notice::record(root(harness), &intent()).unwrap();
    harness
        .writer()
        .deliver_restart_notices(&mut Delivery::default(), true)
        .await;
}

#[tokio::test]
async fn a_lost_ack_is_confirmed_from_history_without_a_second_create() {
    let harness = fixture();
    harness
        .port
        .replies
        .lock()
        .unwrap()
        .push_back(Reply::CreatedUnseen);
    let notice = harness.writer().post_restart_notice(&intent()).await;
    assert_eq!(notice, Notice::Delivered(1000));
    reboot(&harness).await;
    assert_eq!(harness.port.posts(), [TEXT]);
}

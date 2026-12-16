use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::Ordering::Relaxed;

use super::super::{ENABLED, recorded_steering::SteeringSeat};
use super::{Controller, Header, output};
use crate::services::tui_o::store::agy_delivery::TurnKey;
use serde_json::json;

pub fn enable() -> impl Drop {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            ENABLED.store(self.0, Relaxed);
        }
    }
    Restore(ENABLED.swap(true, Relaxed))
}

pub async fn seat(
    controller: &mut Controller,
    dir: &Path,
    header: &Header,
    key: TurnKey,
    gateway: u64,
) -> impl Drop + use<> {
    let mut end = controller.frontier().await.unwrap();
    while output::recorded_prompt(dir, header, key).unwrap().is_none() {
        end = controller.after(end).await.unwrap();
    }
    let epoch = controller.steering_epoch().unwrap();
    SteeringSeat::register(dir, header, key, epoch, gateway, None)
}

pub fn assert_steered(dir: &Path, header: &Header, key: TurnKey, message: u64) {
    let prompt = output::recorded_prompt(dir, header, key).unwrap().unwrap();
    assert!(prompt.steered.contains(&message));
}

pub fn child(execution: uuid::Uuid, answer: bool) -> tokio::process::Child {
    let reply = if answer {
        let update = json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"recovered answer"}});
        let chunk = json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":execution,"update":update}});
        let done = json!({"jsonrpc":"2.0","id":1,"result":{"stopReason":"end_turn"}});
        format!("{chunk}\n{done}\n")
    } else {
        String::new()
    };
    let steered = json!({"jsonrpc":"2.0","id":2,"result":{"stopReason":"end_turn"}});
    let script = r#"ack=
    while IFS= read -r line; do
        case "$line" in
            *"bot update"*) ack="$2";;
            *"fixture/complete"*) printf '%s%s' "$1" "$ack"; break;;
        esac
    done"#;
    tokio::process::Command::new("/bin/sh")
        .args(["-c", script, "fixture", &reply, &format!("{steered}\n")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

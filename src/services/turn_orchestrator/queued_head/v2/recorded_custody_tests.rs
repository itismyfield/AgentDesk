use super::*;
use crate::services::agy_acp::relay::{
    Action, Controller, Direction, Header, Prefix, Record, Relay,
};
use serde_json::json;
use std::path::Path;
use std::process::Stdio;
use tokio::process::Command;

fn queue(dir: &Path) -> Owner {
    Owner::adopt(dir.join("input.json"), "antigravity/test".into()).unwrap()
}

async fn submit(controller: &mut Controller, front: &Front, stop: bool) -> std::io::Result<()> {
    let key = front.1.message_id.to_string();
    let cause = controller.intent(json!({"input":&key})).await.unwrap();
    if stop {
        std::process::exit(71);
    }
    controller
        .accept(Action {
            key,
            cause: cause.start,
            members: vec![],
            direction: Direction::Notification,
            rpc_id: None,
            raw: format!("{}\n", front.1.text).into_bytes(),
        })
        .await
        .map(drop)
}

#[tokio::test]
async fn recorded_queue_survives_controller_exit_on_either_side_of_accept() {
    const ROOT: &str = "ADK_TEST_RECORDED_QUEUE_ROOT";
    if let Some(dir) = std::env::var_os(ROOT) {
        let dir = Path::new(&dir);
        let header: Header =
            serde_json::from_str(&std::env::var("ADK_TEST_RELAY_HEADER").unwrap()).unwrap();
        let mut queue = queue(dir);
        let front = queue.front().unwrap();
        assert!(queue.grant_front(&front).unwrap());
        let claimed = queue.claim_turn(front.1.message_id, &front).unwrap();
        let mut controller = Controller::attach(&dir.join("relay"), &header)
            .await
            .unwrap();
        submit(
            &mut controller,
            &claimed,
            std::env::var("ADK_TEST_STOP").unwrap() == "before",
        )
        .await
        .unwrap();
        std::process::exit(72);
    }
    for stop in ["before", "after"] {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let runtime = crate::services::discord::runtime_store::runtime_root().unwrap();
        std::fs::create_dir_all(&runtime).unwrap();
        let dir = runtime.as_path();
        let input: PendingQueueItem = serde_json::from_value(json!({
            "author_id":7,"message_id":100,"channel_id":41,"source_message_ids":[100],
            "queued_generation":5,"text":"once"
        }))
        .unwrap();
        assert!(queue(dir).enqueue(&input).unwrap());
        let header = Header::new(41, uuid::Uuid::new_v4(), "fixture".into());
        let path = dir.join("relay");
        let relay = Relay::create(&path, header.clone()).unwrap();
        #[cfg(unix)]
        let mut provider = {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "read a && read b && echo \"$a/$b\""]);
            command
        };
        #[cfg(windows)]
        let mut provider = {
            let mut command = Command::new("powershell.exe");
            command.args(["-NoProfile","-NonInteractive","-Command","$a=[Console]::ReadLine(); $b=[Console]::ReadLine(); [Console]::WriteLine($a + '/' + $b)"]);
            command
        };
        let child = provider
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let run = async {
            let mut old = Controller::attach(&path, &header).await.unwrap();
            let status = Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg(format!(
                    "{}::recorded_queue_survives_controller_exit_on_either_side_of_accept",
                    module_path!().split_once("::").unwrap().1
                ))
                .env(ROOT, dir)
                .env(
                    "ADK_TEST_RELAY_HEADER",
                    serde_json::to_string(&header).unwrap(),
                )
                .env("ADK_TEST_STOP", stop)
                .kill_on_drop(true)
                .status()
                .await
                .unwrap();
            assert_eq!(status.code(), Some(if stop == "before" { 71 } else { 72 }));
            let mut next = Controller::attach(&path, &header).await.unwrap();
            assert!(old.intent(json!({"stale":true})).await.is_err());
            let mut owner = queue(dir);
            let front = owner.front().unwrap();
            assert_eq!(front.1.text, input.text);
            let mut reader = Prefix::open(&path, &header).unwrap();
            let mut admitted = false;
            while let Some(entry) = reader.next_until(next.barrier().end).unwrap() {
                if matches!(entry.record, Record::Accepted{action,..} if action.key==input.message_id.to_string())
                {
                    assert!(!admitted);
                    admitted = true;
                }
            }
            assert_eq!(admitted, stop == "after");
            assert!(owner.grant_front(&front).unwrap());
            let claim = owner.claim_turn(input.message_id, &front).unwrap();
            let replay = submit(&mut next, &claim, false).await;
            assert_eq!(replay.is_err(), admitted);
            let mut next = Controller::attach(&path, &header).await.unwrap();
            owner
                .hand_off_claimed((&claim, owner.claim_number()), 0)
                .unwrap();
            assert!(queue(dir).front().is_none());
            let cause = next.intent(json!({"finish":true})).await.unwrap();
            next.accept(Action {
                key: "finish".into(),
                cause: cause.start,
                members: vec![],
                direction: Direction::Notification,
                rpc_id: None,
                raw: b"finish\n".to_vec(),
            })
            .await
            .unwrap();
        };
        let (result, ()) =
            tokio::time::timeout(adk_test_support::test_support::wait::WAIT_CAP, async {
                tokio::join!(biased; relay.run(child),run)
            })
            .await
            .unwrap();
        result.unwrap();
        let mut reader = Prefix::open(&path, &header).unwrap();
        let end = reader.durable_end().unwrap();
        let mut replies = Vec::new();
        while let Some(entry) = reader.next_until(end).unwrap() {
            if let Record::Inbound { raw, .. } = entry.record {
                replies.push(String::from_utf8(raw).unwrap().trim().to_owned());
            }
        }
        assert_eq!(replies, ["once/finish"]);
    }
}

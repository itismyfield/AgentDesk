use super::*;
use crate::services::discord::runtime_store::channel_prefs::{TerminalMove, begin_terminal_move};
use crate::services::session_host::terminal_switch::restore_choices;

const ID: &str = "019e660d-4859-7522-9cee-114140000001";

async fn outside(provider: ProviderKind, kind: HostKind, channel: u64) -> (Rig, PathBuf) {
    let rig = Rig::open(kind, provider.clone(), channel, Some(1141400)).await;
    let path = match provider {
        ProviderKind::Claude => {
            let path = claude_transcript_path(&rig.home, ID, Some(&rig.home)).unwrap();
            append(
                &path,
                &[json!({"type":"user","sessionId":ID,"message":{"content":"earlier"}})],
            );
            let cli = rig.root.path().join("claude");
            std::fs::write(cli, "#!/bin/sh\nif [ \"$1\" = agents ]; then echo '[]'; else echo '2.1.0 (Claude Code)'; fi\n").unwrap();
            path
        }
        _ => {
            let day = rig.home.canonicalize().unwrap().join("sessions/2026/12/24");
            let path = day.join(format!("rollout-2026-12-24T07-00-00-{ID}.jsonl"));
            let now = Utc::now();
            append(
                &path,
                &[json!({"timestamp":now,"type":"session_meta","payload":{
                "id":ID,"timestamp":now,"source":"cli","cwd":rig.home,"originator":"codex_cli_rs"}})],
            );
            path
        }
    };
    let mut original = std::process::Command::new("/bin/true").spawn().unwrap();
    let pid = original.id();
    original.wait().unwrap();
    let moved: TerminalMove = serde_json::from_value(json!({
        "host":kind.as_str(),"resume":{"operation":"bind-test","required":true,
        "native_session":ID,"retired_nonce":"","original":{"process":{"pid":pid,"start":"exited"},
        "path":path,"cwd":rig.home,"home":rig.home,"node":NODE}}
    }))
    .unwrap();
    begin_terminal_move(&rig.pool, channel, &moved)
        .await
        .unwrap();
    restore_choices(&rig.pool).await.unwrap();
    Program::of(&rig).read_by_o(ID.into(), path.clone());
    rig.answers();
    (rig, path)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bind_resume_ordinary_claude_and_first_codex_prompt_once() {
    for (kind, provider, channel) in everywhere(1141410) {
        let (rig, _) = outside(provider, kind, channel).await;
        assert_eq!(rig.turn(), Ok(()));
        assert_eq!(rig.conversation(), ID);
        assert_eq!(taken(&rig.core(kind).world()), [(true, 1)]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bind_resume_reopened_conversation_waits_and_failed_create_keeps_id() {
    for (kind, channel) in CORES.into_iter().zip(1141420..) {
        let (rig, path) = outside(ProviderKind::Codex, kind, channel).await;
        let other = std::fs::File::open(path).unwrap();
        assert!(rig.turn().is_err());
        assert!(rig.core(kind).world().sessions.is_empty());
        drop(other);
        rig.core(kind).reachable(false);
        assert!(rig.turn().is_err());
        rig.core(kind).reachable(true);
        assert_eq!(rig.turn(), Ok(()));
        assert_eq!(rig.conversation(), ID);
        assert_eq!(taken(&rig.core(kind).world()), [(true, 1)]);
    }
}

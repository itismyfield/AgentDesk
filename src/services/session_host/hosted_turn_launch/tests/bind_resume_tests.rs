use super::*;
use crate::services::discord::runtime_store::channel_prefs::{TerminalMove, begin_terminal_move};
use crate::services::session_host::terminal_switch::restore_choices;

const ID: &str = "019e660d-4859-7522-9cee-114140000001";

async fn outside(provider: ProviderKind, kind: HostKind, channel: u64) -> (Rig, PathBuf) {
    use crate::services::session_host::adopted;
    use crate::services::tui_o::{
        channel_policy::{Adoption, Candidate},
        store::{InitOrigin, InitSource, OStore, StoreConfig},
        writer::activation,
    };
    let rig = Rig::vacant(kind, provider.clone(), channel, Some(1141400)).await;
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
    let mut tx = rig.pool.begin().await.unwrap();
    crate::db::dispatched_sessions::hosted_execution::external::register(
        &mut tx,
        &rig.owner,
        &rig.session_key(),
        rig.home.to_str().unwrap(),
        ID,
        async { Ok(()) },
    )
    .await
    .unwrap()
    .unwrap();
    begin_terminal_move(&mut *tx, channel, &moved)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    restore_choices(&rig.pool).await.unwrap();
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, rig.root.path())
        .unwrap()
        .unwrap();
    let sources = || {
        let pin = adopted::pin_transcript(ID, &path).unwrap();
        Ok(vec![InitSource {
            source_id: adopted::source_id(&pin),
            delivery_start: pin.delivery_start,
            prefix_hash: pin.prefix_hash,
        }])
    };
    activation::activate_takeover(
        &store,
        channel,
        (Default::default(), 0),
        || Ok(false),
        &Candidate::new(Adoption::Pending),
        sources,
        InitOrigin::ExternalAdopted,
    )
    .unwrap();
    let era = store.read_era().unwrap().unwrap();
    store.open_channel(&era, channel).unwrap().unwrap();
    rig.answers();
    (rig, path)
}

async fn first(provider: ProviderKind, start: u64) {
    for (kind, channel) in CORES.into_iter().zip(start..) {
        let (rig, _) = outside(provider.clone(), kind, channel).await;
        assert_eq!(rig.turn(), Ok(()));
        assert_eq!(rig.conversation(), ID);
        assert_eq!(taken(&rig.core(kind).world()), [(true, 1)]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ordinary_claude_resumes_after_exit() {
    first(ProviderKind::Claude, 1141410).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_codex_prompt_once_before_session_start() {
    first(ProviderKind::Codex, 1141415).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reopened_conversation_waits() {
    for (kind, channel) in CORES.into_iter().zip(1141420..) {
        let (rig, path) = outside(ProviderKind::Codex, kind, channel).await;
        let file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        let mut other = std::process::Command::new("/bin/cat")
            .stdin(std::process::Stdio::piped())
            .stdout(file)
            .spawn()
            .unwrap();
        let refused = rig.turn();
        drop(other.stdin.take());
        other.wait().unwrap();
        assert!(refused.is_err());
        assert!(rig.core(kind).world().sessions.is_empty());
        assert_eq!(rig.turn(), Ok(()));
        assert_eq!(rig.conversation(), ID);
        assert_eq!(taken(&rig.core(kind).world()), [(true, 1)]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn input_waits_while_the_original_window_runs() {
    use crate::services::session_host::herdr::pane_probe::{HostOs, ProcessOs, start_text};
    use crate::services::session_host::thread_host::{begin_switch, registration};
    for (kind, channel) in CORES.into_iter().zip(1141440..) {
        let (rig, _) = outside(ProviderKind::Codex, kind, channel).await;
        let mut window = std::process::Command::new("/bin/cat")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut intent = registration(channel).unwrap();
        let process = &mut intent.original.as_mut().unwrap().process;
        process.pid = window.id();
        process.start = start_text(HostOs.start(window.id()).unwrap().identity);
        begin_switch(channel, kind, Some(intent));
        let refused = rig.turn();
        drop(window.stdin.take());
        window.wait().unwrap();
        assert!(refused.is_err());
        assert!(rig.core(kind).world().sessions.is_empty());
        assert_eq!(rig.turn(), Ok(()));
        assert_eq!(rig.conversation(), ID);
        assert_eq!(taken(&rig.core(kind).world()), [(true, 1)]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_create_keeps_id() {
    for (kind, provider, channel) in everywhere(1141430) {
        let (rig, _) = outside(provider, kind, channel).await;
        rig.core(kind).world().crash = true;
        assert!(rig.turn().is_err());
        rig.core(kind).world().down = false;
        assert_eq!(rig.turn(), Ok(()));
        assert_eq!(rig.conversation(), ID);
        assert_eq!(taken(&rig.core(kind).world()), [(false, 0), (true, 1)]);
    }
}

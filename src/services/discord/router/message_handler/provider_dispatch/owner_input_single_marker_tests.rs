use super::*;
use crate::test_support::wait::{WAIT_CAP, await_within};
use tokio::io::AsyncWriteExt;

fn active_root() -> crate::config::TestRuntimeRootGuard {
    let root = crate::config::TestRuntimeRootGuard::new();
    let generation = discord::runtime_store::generation_path().unwrap();
    fs::create_dir_all(generation.parent().unwrap()).unwrap();
    fs::write(generation, "1").unwrap();
    root
}

fn pause_next_load(rig: &IntakeRig) -> tokio::net::UnixListener {
    let socket = rig._tmux.root.path().join("input-barrier.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let script = rig._tmux.root.path().join("input-barrier.py");
    fs::write(
        &script,
        format!(
            "import socket\ns = socket.socket(socket.AF_UNIX)\ns.connect({})\ns.sendall(b'R')\ns.recv(1)\n",
            serde_json::to_string(&socket).unwrap()
        ),
    )
    .unwrap();
    let shim = rig._tmux.root.path().join("tmux");
    let original = fs::read_to_string(&shim).unwrap();
    let once = rig._tmux.root.path().join("input-barrier-used");
    let hook = format!(
        "case \"$*\" in *load-buffer*) if [ ! -e '{once}' ]; then : > '{once}'; python3 '{script}'; fi ;; esac\n",
        once = once.display(),
        script = script.display()
    );
    let wrapped = original.replacen("#!/bin/sh\n", &format!("#!/bin/sh\n{hook}"), 1);
    assert_ne!(wrapped, original);
    fs::write(shim, wrapped).unwrap();
    listener
}

fn reaction_ops(rig: &IntakeRig) -> Vec<(char, bool)> {
    rig.shared
        .turn_view_reconciler
        .ops()
        .into_iter()
        .filter(|op| op.target.channel_id == rig.channel)
        .map(|op| (op.emoji, op.add))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn busy_crash_snapshot_before_first_key_preserves_the_accepted_original() {
    if !creator_child(concat!(
        "services::discord::router::message_handler::provider_dispatch::owner_input::tests::rollback::single_marker::",
        "busy_crash_snapshot_before_first_key_preserves_the_accepted_original"
    )) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let rig = IntakeRig::new(7_991_105, true).await;
    let _gate = discord::router::busy_inject_support::open_gate(rig.channel.get());
    let listener = pause_next_load(&rig);
    let message = rig.state().await["items"][0]["message_id"]
        .as_u64()
        .unwrap();
    let (drive, mut settled) = rig.drive();
    discord::queue_io::input_owner::drive::wake(drive);
    let (mut control, _) = await_within(listener.accept(), WAIT_CAP).await.unwrap();
    assert_eq!(
        await_within(control.read_u8(), WAIT_CAP).await.unwrap(),
        b'R'
    );
    assert!(events(&rig.renderer).is_empty());
    assert!(reaction_ops(&rig).is_empty());
    let persistence = discord::queue_dispatch::persistence_context(
        &rig.shared,
        &rig.shared.provider,
        rig.channel,
    );
    let (path, namespace) =
        crate::services::turn_orchestrator::v2_queue(&persistence, rig.channel).unwrap();
    let snapshot = path.with_extension("crash.json");
    fs::copy(path, &snapshot).unwrap();
    let registry = ChannelMailboxRegistry::default();
    let recovered = registry.handle(rig.channel);
    let history_path = snapshot.with_extension("history.json");
    let history =
        crate::services::tui_input::human_frame::history::v2::Registry::at(history_path.clone());
    let now = chrono::Utc::now().timestamp_millis().max(0) as u64 + 86_400_000;
    assert_eq!(
        await_within(
            discord::queue_io::input_owner::recovery::recover(
                &recovered,
                (snapshot, namespace),
                history,
                None,
                ("claude", rig.channel.get(), now)
            ),
            WAIT_CAP
        )
        .await,
        Ok(0)
    );
    let state = recovered
        .v2_request(|slot| slot.as_ref().ok_or("owner")?.json())
        .await
        .unwrap();
    let _: Value = serde_json::from_str(&fs::read_to_string(history_path).unwrap()).unwrap();
    let queued = state["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["message_id"] == message)
        .count();
    let retained = state["retained_inputs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["input"]["original"]["message_id"] == message)
        .count();
    assert_eq!(
        queued + retained,
        1,
        "a crash keeps exactly one durable original: {state}"
    );
    assert!(reaction_ops(&rig).is_empty());
    await_within(control.write_all(b"G"), WAIT_CAP)
        .await
        .unwrap();
    assert_eq!(
        await_within(settled.recv(), WAIT_CAP).await.unwrap(),
        Ok(())
    );
    assert_eq!(reaction_ops(&rig), [('➕', true)]);
}


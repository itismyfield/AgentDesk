//! The owner's busy Codex tmux branch from `provider_dispatch::execute`: a real pane drawing a
//! captured busy Codex screen under a traced tmux, the owner's actor, and the pane's own record.
use super::tests::{AUTHOR, NAME, PROMPT, Rig, owned};
use super::*;
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::claude_tui::input::submission::tests::wait;
use crate::services::provider::ProviderKind;
use crate::services::tui_input::submission_tmux::guarded::transport_tests::Fixture;
use std::fs;
use std::path::Path;

const ROWS: usize = 40;

fn fixture(name: &str) -> String {
    let dir = Path::new(crate::runtime_layout::REPO_ROOT).join("tests/fixtures/codex_busy_inject");
    fs::read_to_string(dir.join(name)).unwrap()
}

/// A pane that draws the bottom of a captured busy, or idle, Codex screen with the cursor in its
/// empty composer; a paste is recorded and drawn in the composer, and each Enter is recorded.
fn codex_renderer(f: &Fixture, name: &str, idle: bool) -> std::path::PathBuf {
    codex_renderer_in(f, name, idle, None)
}

/// As `codex_renderer`, with the pane's process started in `dir` when given.
pub(super) fn codex_renderer_in(
    f: &Fixture,
    name: &str,
    idle: bool,
    dir: Option<&Path>,
) -> std::path::PathBuf {
    let root = f.root.path().join(name);
    let script = f.root.path().join("codex-busy-renderer.py");
    let width = write_codex_renderer(&root, &script, idle);
    let command = format!("exec python3 '{}' '{}'", script.display(), root.display());
    let height = ROWS.to_string();
    let mut session = vec!["new-session", "-d", "-P", "-F", "#{pane_id}", "-s", name];
    let dir = dir.map(|dir| dir.display().to_string());
    if let Some(dir) = dir.as_deref() {
        session.extend(["-c", dir]);
    }
    session.extend(["-x", width, "-y", &height, &command]);
    let pane = f.tmux(&session);
    f.tmux(&["set-window-option", "-t", &pane, "window-size", "manual"]);
    f.tmux(&["resize-window", "-t", &pane, "-x", width, "-y", &height]);
    wait("codex-renderer", || root.join("ready").exists());
    wait("codex-renderer-capture", || {
        f.tmux(&["capture-pane", "-p", "-t", &pane])
            .contains("Ask Codex")
    });
    root
}

fn write_codex_renderer(root: &Path, script: &Path, idle: bool) -> &'static str {
    fs::create_dir(root).unwrap();
    // An idle pane is a captured idle Codex composer at 80 columns, drawn at the pane's bottom.
    let (shown, width) = if idle {
        let idle = Path::new(crate::runtime_layout::REPO_ROOT)
            .join("tests/fixtures/tui_input/codex-status-sol-80-idle.ansi");
        let pad = "\n".repeat(ROWS);
        (pad + &fs::read_to_string(idle).unwrap(), "80")
    } else {
        (fixture("busy_empty.ansi"), "160")
    };
    let lines: Vec<&str> = shown.lines().collect();
    let rows = &lines[lines.len() - ROWS..];
    let plain = |row: &str| crate::services::codex_tui::input::strip_ansi_escape_sequences(row);
    let prompt = rows.iter().rposition(|row| plain(row).starts_with('›'));
    fs::write(root.join("screen"), rows.join("\n")).unwrap();
    fs::write(root.join("prompt-row"), prompt.unwrap().to_string()).unwrap();
    let rollout: String = fixture("model_turn.jsonl")
        .lines()
        .take(11)
        .map(|line| format!("{line}\n"))
        .collect();
    fs::write(root.join("transcript"), rollout).unwrap();
    fs::write(
        script,
        r#"import os, pathlib, signal, sys, tty
signal.alarm(int(sys.argv[2]) if len(sys.argv) > 2 else 600)
tty.setraw(0)
root = pathlib.Path(sys.argv[1])
rows = (root / 'screen').read_text().split('\n')
at = int((root / 'prompt-row').read_text())
def render(draft):
    shown = list(rows)
    if draft: shown[at] = '› ' + draft
    out = '\x1b[?2004h\x1b[2J' + ''.join('\x1b[%d;1H%s' % (i + 1, row) for i, row in enumerate(shown))
    os.write(1, (out + '\x1b[%d;%dH' % (at + 1, 3 + len(draft))).encode())
def event(name):
    with (root / 'events').open('a') as out: out.write(name + '\n')
render('')
(root / 'ready').write_text('ready')
pending = b''
while True:
    pending += os.read(0, 65536)
    if pending.startswith(b'\x1b[200~') and b'\x1b[201~' in pending:
        body, pending = pending[6:].split(b'\x1b[201~', 1)
        (root / 'body').write_bytes(body); event('paste')
        render(body.decode().split('\n')[0])
    if b'\r' in pending:
        event('Enter'); render(''); pending = b''
"#,
    )
    .unwrap();
    width
}

#[tokio::test]
async fn codex_renderer_exits_after_test_parent_is_killed() {
    use crate::services::process::{configure_child_process_group, wait_with_output_timeout};
    use crate::test_support::wait::{await_within, poll_within};
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncBufReadExt, BufReader};

    struct KillTmux(Command);
    impl Drop for KillTmux {
        fn drop(&mut self) {
            if let Ok(child) = self.0.spawn() {
                let _ = wait_with_output_timeout(child, Duration::from_secs(2), "tmux cleanup");
            }
        }
    }

    let lifetime = Duration::from_secs(5);
    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let socket = temp.path().join("tmux.sock");
    let root = temp.path().join("renderer");
    let script = temp.path().join("codex-busy-renderer.py");
    let width = write_codex_renderer(&root, &script, false);
    let tmux = {
        let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|path| path.join("tmux"))
            .find(|path| path.is_file())
            .expect("real tmux required")
    };
    let mut cleanup = Command::new(&tmux);
    configure_child_process_group(&mut cleanup);
    cleanup
        .arg("-S")
        .arg(&socket)
        .arg("kill-server")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let _cleanup = KillTmux(cleanup);
    // Report the pane PID after tmux starts, then keep this test process alive on its stdin pipe.
    let mut launcher = tokio::process::Command::new("sh");
    launcher
        .args([
            "-c",
            r#"pid=$("$@") || exit; printf '%s\n' "$pid"; read -r unused"#,
            "renderer-parent",
        ])
        .arg(tmux)
        .arg("-S")
        .arg(&socket)
        .args([
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-P",
            "-F",
            "#{pane_pid}",
        ])
        .args(["-x", width, "-y", &ROWS.to_string(), "python3"])
        .arg(&script)
        .arg(&root)
        .arg(lifetime.as_secs().to_string())
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    // Allow time for the renderer to start and for tmux to reap it after the alarm.
    let exit_deadline = Instant::now() + lifetime + Duration::from_secs(5);
    let mut parent = launcher.spawn().unwrap();
    let mut stdout = BufReader::new(parent.stdout.take().unwrap());
    let mut line = String::new();
    await_within(stdout.read_line(&mut line), lifetime)
        .await
        .unwrap();
    let pid: libc::pid_t = line.trim().parse().expect("renderer pane PID");
    assert!(pid > 0);
    let ready = root.join("ready");
    poll_within(
        async || ready.exists().then_some(()).ok_or("no ready marker".into()),
        lifetime,
        "Codex renderer readiness",
    )
    .await
    .unwrap();
    // A zero signal probes this positive PID without delivering a signal.
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0, "renderer must be alive");
    parent.start_kill().unwrap();
    let status = await_within(parent.wait(), lifetime).await.unwrap();
    assert_eq!(status.signal(), Some(libc::SIGKILL));
    poll_within(
        async || {
            if unsafe { libc::kill(pid, 0) } == -1
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                return Ok(());
            }
            Err(format!("Codex renderer PID {pid} survived its test parent"))
        },
        exit_deadline.saturating_duration_since(Instant::now()),
        "Codex renderer exit",
    )
    .await
    .unwrap();
}

fn codex_rig(name: &str, channel: u64) -> Rig {
    codex_rig_on(name, channel, false)
}

pub(super) fn codex_rig_on(name: &str, channel: u64, idle: bool) -> Rig {
    let f = Fixture::after_shared_test_env_lock();
    let renderer = codex_renderer(&f, name, idle);
    owned(f, name, channel, renderer, "codex")
}

impl Rig {
    fn codex(&self) -> Result<(), String> {
        self.dispatch(ProviderKind::Codex, target::Phase::Busy, &self.transcript())
    }

    fn pasted(&self) -> String {
        fs::read_to_string(self.renderer.join("body")).unwrap_or_default()
    }

    fn frame(&self) -> String {
        busy_inject::frame("discord", AUTHOR, NAME, &self.nonce, PROMPT)
    }
}

#[test]
fn owner_drive_codex_delivers_draft_busy_and_unknown_turn_once() {
    use crate::services::discord::queue_io::input_owner::drive::{Drive, Handoff, wake};
    use std::sync::Arc;
    use std::time::Duration;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let ready =
        include_str!("../../../../../../tests/fixtures/tui_input/codex-status-sol-80-idle.ansi");
    let draft = ready.replace("\x1b[2mAsk Codex to do anything\x1b[0m", "a person's draft");
    let busy = format!("• Working (12s • esc to interrupt)\n{ready}");
    let control_words = ready.replace(
        "\x1b[2mAsk Codex to do anything\x1b[0m",
        "Approval required: my draft text",
    );
    let banner = include_str!(
        "../../../../../../tests/fixtures/tui_input/codex-0.160.0-security-banner.ansi"
    );
    for (n, phase, screen, rollout) in [
        (0, target::Phase::Busy, draft.as_str(), Some("")),
        (1, target::Phase::Busy, busy.as_str(), Some("{not json}\n")),
        (2, target::Phase::Busy, draft.as_str(), None),
        (3, target::Phase::Idle, draft.as_str(), None),
        (4, target::Phase::Idle, busy.as_str(), None),
        (5, target::Phase::Idle, banner, None),
        (
            6,
            target::Phase::Idle,
            "an unfamiliar composer layout",
            None,
        ),
        (7, target::Phase::Idle, control_words.as_str(), None),
        (8, target::Phase::Busy, ready, None),
        (
            9,
            target::Phase::Idle,
            "\n› /a person's draft\n\n  100% context left",
            None,
        ),
    ] {
        let name = format!("oc-deliver-{n}");
        let rig = codex_rig_on(&name, 7_676_100 + n, true);
        if let Some(rollout) = rollout {
            fs::write(rig.transcript(), rollout).unwrap();
        }
        // All effect threads read this capture through the existing tmux fixture.
        let shim = rig.f.root.path().join("tmux");
        let inner = rig.f.root.path().join("tmux-inner");
        let capture = rig.f.root.path().join("delivery-capture");
        fs::write(&capture, screen).unwrap();
        fs::rename(&shim, &inner).unwrap();
        let counter = rig.f.root.path().join("cursor-reads");
        let cursor = if n == 8 {
            format!(
                "case \"$*\" in *cursor_x*) n=$(cat '{}' 2>/dev/null || echo 0); n=$((n+1)); echo \"$n\" > '{}'; '{}' \"$@\" | awk -F '|' -v n=\"$n\" 'BEGIN {{OFS=\"|\"}} {{$5=($5+n)%$3; print}}'; exit 0 ;; esac\n",
                counter.display(),
                counter.display(),
                inner.display()
            )
        } else {
            String::new()
        };
        fs::write(&shim, format!("#!/bin/sh\n{cursor}case \"$*\" in *capture-pane*) cat '{}'; exit 0 ;; esac\nexec '{}' \"$@\"\n", capture.display(), inner.display())).unwrap();
        fs::set_permissions(&shim, fs::metadata(&inner).unwrap().permissions()).unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        let handoff: Handoff = Arc::new(move |front| {
            let (reply, settled) = tokio::sync::oneshot::channel();
            send.send((front, reply)).unwrap();
            Box::pin(async move { settled.await.unwrap() })
        });
        let (settle_send, settle_receive) = std::sync::mpsc::channel();
        let drive = Arc::new(Drive {
            notice: None,
            mailbox: rig.mailbox.clone(),
            channel: rig.channel,
            handoff,
            settled: Some(Arc::new(move || {
                settle_send.send(()).unwrap();
                Box::pin(async {})
            })),
        });
        {
            let _entered = rig.runtime.enter();
            wake(drive.clone());
        }
        let (front, reply) = receive
            .recv_timeout(Duration::from_secs(5))
            .expect("owner drive handoff");
        let result = rig.handoff(front, ProviderKind::Codex, phase, &rig.transcript());
        reply.send(result.clone()).unwrap();
        assert_eq!(result, Ok(()), "case {n}");
        assert_eq!(rig.events(), ["paste", "Enter"], "case {n}");
        let expected = if phase == target::Phase::Busy {
            rig.frame()
        } else {
            codex_herdr_frame(PROMPT).unwrap()
        };
        assert_eq!(rig.pasted(), expected, "case {n}");
        rig.delivered();
        settle_receive
            .recv_timeout(Duration::from_secs(5))
            .expect("drive settled after delivery");
        {
            let _entered = rig.runtime.enter();
            wake(drive.clone());
            wake(drive);
        }
        settle_receive
            .recv_timeout(Duration::from_secs(5))
            .expect("duplicate wake exhausted the queue");
        assert!(
            receive.try_recv().is_err(),
            "original submitted again in case {n}"
        );
        assert_eq!(rig.events(), ["paste", "Enter"], "case {n}");
    }
}

/// A Codex modal on an idle pane holds the front and leaves the composer read with the held watch:
/// nothing is handed on while it stays, a ready composer wakes the drive to deliver once.
#[test]
fn a_codex_modal_that_closes_wakes_the_drive_to_deliver_once() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let ready =
        include_str!("../../../../../../tests/fixtures/tui_input/codex-status-sol-80-idle.ansi");
    let modal = format!("Approval required?\n1. Yes\n2. No\n{}", ready.trim_start());
    let rig = codex_rig_on("oc-watch", 7_676_140, true);
    let (shim, inner) = (
        rig.f.root.path().join("tmux"),
        rig.f.root.path().join("tmux-inner"),
    );
    let shown = rig.f.root.path().join("held-capture");
    fs::write(&shown, &modal).unwrap();
    fs::rename(&shim, &inner).unwrap();
    let script = format!(
        "#!/bin/sh\ncase \"$*\" in *capture-pane*) cat '{}'; exit 0 ;; esac\nexec '{}' \"$@\"\n",
        shown.display(),
        inner.display()
    );
    fs::write(&shim, script).unwrap();
    fs::set_permissions(&shim, fs::metadata(&inner).unwrap().permissions()).unwrap();
    let (drive, inbox) = rig.drive();
    rig.wake(&drive);
    let idle = (ProviderKind::Codex, target::Phase::Idle);
    let held = rig.serve(&inbox, &idle, 10);
    assert_eq!(held, Some(Err("NotSent(\"Modal\")".into())));
    assert_eq!(
        rig.serve(&inbox, &idle, 5),
        None,
        "an open modal hands nothing on"
    );
    fs::write(&shown, ready).unwrap();
    assert_eq!(rig.serve(&inbox, &idle, 15), Some(Ok(())));
    assert_eq!(rig.events(), ["paste", "Enter"]);
    rig.delivered();
}

#[test]
fn owner_codex_changed_source_and_late_copy_mode_never_receive_payload() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    for (n, copy_mode) in [(0, false), (1, true)] {
        let name = format!("oc-late-hold-{n}");
        let rig = codex_rig(&name, 7_676_130 + n);
        if copy_mode {
            rig.mark(
                "before-paste",
                &format!(
                    "'{}' -L '{}' -f /dev/null copy-mode -t '={name}:'",
                    rig.f.real.display(),
                    rig.f.socket
                ),
            );
        } else {
            rig.mark(
                "after-load",
                &format!("truncate -s 0 '{}'", rig.transcript().display()),
            );
        }
        let result = rig.codex();
        assert!(result.is_err(), "case {n}: {result:?}");
        assert!(rig.events().is_empty(), "case {n}: {:?}", rig.events());
    }
}

/// A buffer load that fails once and loads again before the hold commits is still the hold's
/// cause clearing: the watch's first look wakes the drive, which pastes and enters once.
#[test]
fn an_idle_codex_load_that_fails_once_is_pasted_once_without_another_wake() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let rig = codex_rig_on("oc-load-once", 7_676_150, true);
    rig.mark("fail-load", "once");
    let (drive, inbox) = rig.drive();
    rig.wake(&drive);
    let idle = (ProviderKind::Codex, target::Phase::Idle);
    let held = rig.serve(&inbox, &idle, 10);
    assert_eq!(held, Some(Err("NotSent(\"LoadFailed\")".into())));
    assert_eq!(rig.serve(&inbox, &idle, 15), Some(Ok(())));
    assert_eq!(rig.events(), ["paste", "Enter"]);
    rig.delivered();
}

// A child must inherit the stable PATH, not another test's short-lived tmux shim.
fn capacity_child(test: &str) -> bool {
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    crate::services::discord::admin_host_guard::tests::api_child(test)
}

/// A turn whose Enter went but whose settlement could not be stored holds the slot the same way.
#[test]
fn a_sent_idle_turn_whose_settlement_fails_holds_its_capacity_until_its_ai_turn_ends_pg() {
    let path = module_path!().split_once("::").unwrap().1;
    let name =
        "a_sent_idle_turn_whose_settlement_fails_holds_its_capacity_until_its_ai_turn_ends_pg";
    if capacity_child(&format!("{path}::{name}")) {
        holds_capacity_to_the_turn_end();
    }
}

/// A refusal before the first key whose not-sent custody cannot be stored either still proves
/// nothing went: no AI turn is awaited and the slot returns at once.
#[test]
fn an_unsent_idle_write_whose_custody_fails_returns_its_capacity_at_once_pg() {
    let path = module_path!().split_once("::").unwrap().1;
    let name = "an_unsent_idle_write_whose_custody_fails_returns_its_capacity_at_once_pg";
    if capacity_child(&format!("{path}::{name}")) {
        unsent_returns_its_capacity_at_once();
    }
}

/// A one-slot node with a database for its leases, and an idle Codex owner on `channel`.
fn slot_rig(name: &str, channel: u64) -> (tempfile::TempDir, Rig, TestPostgresDb, sqlx::PgPool) {
    let data = tempfile::tempdir().unwrap();
    let mut config = crate::config::Config::default();
    config.data.dir = data.path().to_path_buf();
    config.cluster.enabled = true;
    config.cluster.execution_slots = Some(1);
    crate::config_live_reload::install(config);
    let rig = codex_rig_on(name, channel, true);
    let db = rig.runtime.block_on(TestPostgresDb::create());
    let pool = rig.runtime.block_on(db.connect_and_migrate());
    rig.pool.set(pool.clone()).unwrap();
    (data, rig, db, pool)
}

fn leases(rig: &Rig, pool: &sqlx::PgPool) -> i64 {
    let count = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM node_execution_leases");
    rig.runtime.block_on(count.fetch_one(pool)).unwrap()
}

type Capacity =
    Result<Option<crate::services::cluster::execution_capacity::ExecutionGuard>, String>;

fn other_run(rig: &Rig, pool: &sqlx::PgPool, channel: u64) -> Capacity {
    let _entered = rig.runtime.enter();
    let cancel = std::sync::Arc::new(crate::services::provider::CancelToken::new());
    crate::services::cluster::execution_capacity::acquire(Some(pool), "codex", channel, cancel)
}

/// A shell line that changes the owner's snapshot file behind it, so each later commit fails.
fn outside_write(channel: u64) -> String {
    let root = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
    let path = root.join(format!("claude/input-owner-dispatch/{channel}.json"));
    format!("printf '\\n' >> '{}'", path.display())
}

fn holds_capacity_to_the_turn_end() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (_data, rig, db, pool) = slot_rig("oc-slot", 7_272_539);
    rig.mark("after-Enter", &outside_write(7_272_539));
    let (settled, answer) = tokio::sync::oneshot::channel();
    let claim = rig.claim(&rig.granted_front()).unwrap();
    let transcript = rig.transcript();
    std::thread::scope(|scope| {
        // Inside the scope, so a failed assertion drops it and ends the held AI turn.
        let (release, turn) = std::sync::mpsc::channel::<()>();
        let until_done: super::UntilDone = Box::new(move || {
            let _ = turn.recv();
            Ok(())
        });
        let first = scope.spawn(|| {
            let how = (
                ProviderKind::Codex,
                target::Phase::Idle,
                transcript.as_path(),
            );
            rig.execute_until(claim, how, settled, Some(until_done))
        });
        let wait = async { tokio::time::timeout(std::time::Duration::from_secs(20), answer).await };
        let answered = rig.runtime.block_on(wait);
        let (held, refused) = (leases(&rig, &pool), other_run(&rig, &pool, 7_272_540).err());
        let waiting = release.send(()).is_ok();
        let first = first.join().unwrap();
        assert!(
            waiting,
            "the capacity holder ended before the AI turn: {first:?}; tmux={}",
            rig.f.real.display()
        );
        // The store's refusal after the Enter, never read as a write that surely did not land.
        assert!(
            first.as_ref().is_err_and(|e| !effect::surely_unsent(e)),
            "{first:?}"
        );
        assert_eq!(answered.map(Result::ok), Ok(Some(first)));
        assert_eq!(held, 1, "the lease stays while the AI turn runs");
        assert!(
            refused.is_some_and(|e| e.contains("exhausted")),
            "the slot stays taken"
        );
    });
    assert_eq!(rig.events(), ["paste", "Enter"], "the turn was sent");
    assert_eq!(leases(&rig, &pool), 0, "released once the turn ended");
    let next = other_run(&rig, &pool, 7_272_540).expect("the returned slot");
    assert!(next.is_some());
    assert!(
        other_run(&rig, &pool, 7_272_546).is_err(),
        "returned once: one slot, now taken"
    );
    drop(next);
    rig.runtime.block_on(db.drop());
}

fn unsent_returns_its_capacity_at_once() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (_data, rig, db, pool) = slot_rig("oc-unsent", 7_272_547);
    // After the buffer loads and before the payload commit, so no key ever follows.
    rig.mark("after-load", &outside_write(7_272_547));
    let observed = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = observed.clone();
    let until_done: super::UntilDone = Box::new(move || {
        counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    });
    let (settled, _answer) = tokio::sync::oneshot::channel();
    let claim = rig.claim(&rig.granted_front()).unwrap();
    let how = (ProviderKind::Codex, target::Phase::Idle, rig.transcript());
    let result = rig.execute_until(claim, (how.0, how.1, &how.2), settled, Some(until_done));
    let observed = observed.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(observed, 0, "no AI turn is awaited: {result:?}");
    assert!(
        result.as_ref().is_err_and(|e| effect::surely_unsent(e)),
        "{result:?}"
    );
    assert!(!rig.events().contains(&"paste".to_string()), "no content");
    assert_eq!(leases(&rig, &pool), 0, "returned at once");
    let next = other_run(&rig, &pool, 7_272_540).expect("the returned slot");
    assert!(next.is_some());
    drop(next);
    rig.runtime.block_on(db.drop());
}

/// A pane or load failure before the first key holds the front on a timed readiness
/// hold told at 30 s and 2 min; a modal waits untimed and is told nothing; a bad prompt is dropped.
#[test]
fn a_codex_pane_or_load_failure_holds_timed_and_a_modal_waits_untimed() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let ready =
        include_str!("../../../../../../tests/fixtures/tui_input/codex-status-sol-80-idle.ansi");
    let modal = format!("Approval required?\n1. Yes\n2. No\n{}", ready.trim_start());
    for (offset, reason, timed) in [
        (1, "PaneUnavailable", true),
        (2, "LoadFailed", true),
        (3, "Modal", false),
        (4, "invalid_prompt", false),
    ] {
        let channel = 8_459_260 + offset;
        let _switch =
            crate::services::claude_tui::owner_input::force_pre_key_hold_for_test(channel);
        let rig = codex_rig_on(&format!("s1a-codex-{offset}"), channel, true);
        if reason == "LoadFailed" {
            rig.mark("fail-load", "");
        }
        if matches!(reason, "PaneUnavailable" | "Modal") {
            let shim = rig.f.root.path().join("tmux");
            let original = rig.f.root.path().join("tmux-pre-key");
            let screen = rig.f.root.path().join("modal");
            fs::write(&screen, &modal).unwrap();
            fs::rename(&shim, &original).unwrap();
            let capture = if reason == "Modal" {
                format!("cat '{}'; exit 0", screen.display())
            } else {
                "exit 1".into()
            };
            fs::write(&shim, format!(
                "#!/bin/sh\ncase \"$*\" in *capture-pane*) {capture} ;; esac\nexec '{}' \"$@\"\n",
                original.display(),
            )).unwrap();
            fs::set_permissions(&shim, fs::metadata(&original).unwrap().permissions()).unwrap();
        }
        let front = rig.granted_front();
        let claim = rig.claim(&front).unwrap();
        let provider = ProviderKind::Codex;
        let registration = rig.registration(
            &provider,
            target::Phase::Idle,
            &rig.transcript(),
            Execution::LocalTui,
        );
        let (settled, _) = tokio::sync::oneshot::channel();
        let outcome = rig.with_turn(&provider, Some(&rig.name), |mut turn, sender| {
            if reason == "invalid_prompt" {
                turn.prompt = "\0invalid";
            }
            execute_front(turn, sender, claim, registration, settled)
        });
        assert!(
            outcome.as_ref().is_err_and(|error| error.contains(reason)),
            "{outcome:?}"
        );
        assert!(rig.events().is_empty());
        let state = rig.snapshot();
        assert!(state["head_injection"].is_null(), "{state}");
        if reason == "invalid_prompt" {
            assert_eq!(state["items"], serde_json::json!([]));
        } else {
            assert_eq!(state["items"][0]["message_id"], rig.original.message_id);
            if timed {
                assert_eq!(state["readiness_holds"][0]["started_at_ms"], 10_000);
            } else {
                assert!(state["readiness_holds"].is_null());
            }
            // The timed hold is told at 30 s and 2 min, once each, keeps the front to its 10 min
            // cap and is retained past it; the modal's wait is told nothing and stays.
            let told = rig.mailbox.v2_request(|slot| {
                let owner = slot.as_mut().ok_or("no owner")?;
                let mut told = Vec::new();
                for at in [40_000, 130_000, 670_000] {
                    if let Some(claimed) = owner.claim_hold_notice(at)? {
                        owner.finish_hold_notice(&claimed, Some(9_002))?;
                        told.push(claimed.stage);
                    }
                }
                owner.tick(600_000)?;
                let capped = owner.front().is_some();
                owner.tick(670_000)?;
                Ok((told, capped, owner.front().is_some()))
            });
            let told = rig.runtime.block_on(told).unwrap();
            let stages: &[u8] = if timed { &[1, 2] } else { &[] };
            let at_11_min = (told.0.as_slice(), told.1, told.2);
            assert_eq!(at_11_min, (stages, true, !timed), "{reason}");
            let after = rig.snapshot();
            let retained = after["retained_inputs"].as_array().map_or(0, Vec::len);
            assert_eq!(retained, usize::from(timed), "{reason}: {after}");
        }
    }
}

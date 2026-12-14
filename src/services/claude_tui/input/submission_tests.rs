use super::*;
#[cfg(test)]
use crate::services::claude_tui::submission_fence::with_scope;
use crate::services::claude_tui::submission_fence::{PreSubmitPersistenceRefused, SubmissionFence};
use crate::services::tui_input::submission_tmux::guarded::transport_tests::Fixture;
use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const PROMPT: &str = "[User: test]\nprepared question";
pub(crate) const FAST: Timing = Timing {
    lock_retries: &[],
    settle: Duration::from_millis(30),
    confirm_window: Duration::from_secs(1),
    confirm_poll: Duration::from_millis(10),
};

pub fn view(text: &str, stashed: bool) -> String {
    format!(
        "{}\n{}\n❯\u{a0}{}\n{}\n  ⏵⏵ bypass permissions on (shift+tab to cycle)\n",
        if stashed { "› stashed" } else { "" },
        "─".repeat(160),
        text.replace('\n', "\n  "),
        "─".repeat(160)
    )
}
fn quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}
pub fn wait(phase: &str, mut ready: impl FnMut() -> bool) {
    eprintln!("fixture phase={phase} waiting");
    let deadline = Instant::now() + Duration::from_secs(4);
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "fixture phase={phase} did not become ready"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    eprintln!("fixture phase={phase} reached");
}

/// Append a scripted answer and its idle marker, optionally with an explicit terminal record.
pub fn append_turn_answer(transcript: &Path, answer: &str, session: Option<&str>, idle: &str) {
    use std::io::Write;

    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(transcript)
        .unwrap();
    let stop = session.map_or_else(String::new, |session| {
        let summary = serde_json::json!({
            "type": "system", "subtype": "stop_hook_summary", "sessionId": session
        });
        format!("{summary}\n")
    });
    writeln!(file, "{answer}\n{stop}{}", idle.trim_end()).unwrap();
}

/// In this fixture only the explicit terminal record supplies the Done event's session ID.
pub fn assert_turn_completed(
    (result, messages): (
        Result<(), String>,
        Vec<crate::services::agent_protocol::StreamMessage>,
    ),
    session: Option<&str>,
    turn: &str,
) {
    use crate::services::agent_protocol::StreamMessage;

    assert_eq!(result, Ok(()), "{turn}'s observer completes once");
    if let Some(session) = session {
        let done: Vec<_> = messages
            .iter()
            .filter_map(|message| match message {
                StreamMessage::Done { session_id, .. } => Some(session_id.as_deref()),
                _ => None,
            })
            .collect();
        assert_eq!(done, [Some(session)], "{turn}'s terminal record");
    }
}

/// A scripted `tmux` first on PATH for the managed idle path. Every capture shows `screen`;
/// each payload write (load, paste, key) is recorded with the durable managed phase it met.
pub struct ScriptedTmux {
    dir: tempfile::TempDir,
    _path: crate::config::TestEnvVarGuard,
}

impl ScriptedTmux {
    /// The caller holds the shared env lock, as a `TestRuntimeRootGuard` does.
    pub fn new(screen: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = r#"#!/bin/sh
d='@D@'
case "$*" in *show-environment*AGENTDESK_IDENTITY*) printf '%s\n' '@IDENTITY@'; exit 0 ;; esac
echo "$*" >> "$d/argv"
applied=
if [ -f "$d/pinned" ] && [ "$2" = if-shell ]; then
  case "$7" in
    paste-buffer\ *) set -- "$1" paste-buffer ;;
    send-keys\ *) key=${7%% ;*}; set -- "$1" send-keys "${key##* }" ;;
    *) exit 1 ;;
  esac
  applied=PINNED_KEY_APPLIED
fi
if [ "$2" = "$(cat "$d/hold" 2>/dev/null)" ] && [ ! -f "$d/held" ]; then
  touch "$d/held"; n=0
  while [ ! -f "$d/go" ] && [ $n -lt 1000 ]; do sleep 0.01; n=$((n + 1)); done
fi
case "$2" in
has-session)
  if [ -f "$d/cold_launch" ] && [ ! -f "$d/launched" ]; then
    echo "can't find session" >&2
    exit 1
  fi ;;
new-session)
  if [ -f "$d/cold_launch" ]; then
    for last do :; done
    /bin/bash -c "$last" || exit $?
    : > "$d/launched"
  fi ;;
-V) [ ! -f "$d/cold_launch" ] || echo "tmux 3.5a" ;;
display-message) for last do :; done
  case "$last" in
    '#{pane_dead}'|'#{pane_in_mode}') echo 0 ;;
    '#{pid} #{session_id} #{window_id} #{pane_id} #{pane_pid}')
      if [ -f "$d/replacement" ]; then echo '101 $1 @1 %2 103'
      elif [ -f "$d/pinned" ]; then echo '101 $1 @1 %1 102'
      else echo 1; fi ;;
    *) echo 1 ;;
  esac ;;
capture-pane) [ ! -f "$d/capture_fail" ] || exit 1; cat "$d/screen"; if [ -f "$d/next_screen" ]; then mv "$d/next_screen" "$d/screen"; fi ;;
list-panes) if [ -f "$d/pane_model" ]; then if [ -f "$d/dead" ]; then echo 1; else echo 0; fi; fi ;;
load-buffer|paste-buffer|send-keys)
  n=$(cat "$d/sent" 2>/dev/null || echo 0); echo $((n + 1)) > "$d/sent"
  for last do :; done
  [ "$2" != load-buffer ] || cp "$last" "$d/body"
  case "$2" in load-buffer) key=load ;; paste-buffer) key=paste ;; *) key=$last ;; esac
  echo "$key" >> "$d/sends"
  if [ -f "$d/row" ]; then
    python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["managed_submission"]["phase"])' "$(cat "$d/row")" >> "$d/phases"
  fi
  [ "$(cat "$d/fail" 2>/dev/null)" != "$n" ] || exit 1
  if [ "$key" = Enter ] && [ -f "$d/on_enter" ]; then cat "$d/on_enter" >> "$(cat "$d/on_enter_target")"; fi
  if [ "$key" = Enter ] && [ -f "$d/die_on_enter" ]; then touch "$d/dead"; fi
  if [ -f "$d/on_key" ]; then sh "$d/on_key" "$key"; fi ;;
esac
[ -z "$applied" ] || printf '%s\n' "$applied"
exit 0
"#
        .replace("@D@", &dir.path().display().to_string())
        .replace("@IDENTITY@", &crate::services::session_identity_metadata::runtime_identity("scripted-transport").unwrap().environment_assignment().unwrap());
        let program = dir.path().join("tmux");
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let path =
            crate::config::TestEnvVarGuard::prepend_path_after_shared_test_env_lock(dir.path());
        let tmux = Self { dir, _path: path };
        tmux.show(screen);
        tmux
    }

    pub fn directory(&self) -> &Path {
        self.dir.path()
    }

    pub fn enable_cold_launch(&self) {
        self.set_dead(false);
        fs::write(self.dir.path().join("cold_launch"), "").unwrap();
    }

    pub fn enable_pinned_input(&self) {
        fs::write(self.dir.path().join("pinned"), "").unwrap();
    }

    pub fn show(&self, screen: &str) {
        fs::write(self.dir.path().join("screen"), screen).unwrap();
    }

    /// Holds the first `subcommand` call until `go` exists; `held` appears once it waits.
    pub(crate) fn hold_first(&self, subcommand: &str) -> (PathBuf, PathBuf) {
        fs::write(self.dir.path().join("hold"), subcommand).unwrap();
        (self.dir.path().join("held"), self.dir.path().join("go"))
    }

    /// Fails the `n`-th payload write, counted from 0.
    pub fn fail_send(&self, n: usize) {
        fs::write(self.dir.path().join("fail"), n.to_string()).unwrap();
    }

    /// Notes the managed phase of the row file `row` at every payload write.
    pub fn witness(&self, row: &Path) {
        fs::write(self.dir.path().join("row"), row.display().to_string()).unwrap();
    }

    /// Appends `line` to `file` when Enter arrives, as Claude records the submitted prompt.
    pub fn on_enter(&self, file: &Path, line: &str) {
        fs::write(self.dir.path().join("on_enter"), format!("{line}\n")).unwrap();
        let target = self.dir.path().join("on_enter_target");
        fs::write(target, file.display().to_string()).unwrap();
    }

    pub fn sends(&self) -> Vec<String> {
        events_in(&self.dir.path().join("sends"))
    }

    pub fn phases(&self) -> Vec<String> {
        events_in(&self.dir.path().join("phases"))
    }

    /// The text of the last loaded paste buffer.
    pub fn body(&self) -> String {
        fs::read_to_string(self.dir.path().join("body")).unwrap_or_default()
    }

    /// The subcommands run against `session`'s pane, in order.
    pub fn pane_calls(&self, session: &str) -> Vec<String> {
        let target = format!("={session}:");
        events_in(&self.dir.path().join("argv"))
            .into_iter()
            .filter(|argv| argv.split(' ').any(|arg| arg == target))
            .filter_map(|argv| argv.split(' ').nth(1).map(str::to_string))
            .collect()
    }

    pub fn die_on_enter(&self) {
        fs::write(self.dir.path().join("pane_model"), "1").unwrap();
        fs::write(self.dir.path().join("die_on_enter"), "1").unwrap();
    }

    pub fn set_dead(&self, dead: bool) {
        let flag = self.dir.path().join("dead");
        fs::write(self.dir.path().join("pane_model"), "1").unwrap();
        if dead {
            fs::write(flag, "1").unwrap();
        } else {
            if flag.exists() {
                fs::remove_file(flag).unwrap();
            }
            let die = self.dir.path().join("die_on_enter");
            if die.exists() {
                fs::remove_file(die).unwrap();
            }
        }
    }

    pub fn clear(&self) {
        for file in ["argv", "sends", "sent", "body"] {
            let _ = fs::remove_file(self.dir.path().join(file));
        }
    }
}

fn events_in(file: &Path) -> Vec<String> {
    let text = fs::read_to_string(file).unwrap_or_default();
    text.lines().map(str::to_string).collect()
}

struct Authority {
    admitted: Cell<bool>,
}
impl StashAuthority for Authority {
    fn admits(&self, _: &str) -> bool {
        self.admitted.get()
    }
}

pub fn renderer(f: &Fixture, name: &str, mode: &str) -> PathBuf {
    renderer_with(
        f,
        name,
        mode,
        view("js", false),
        "{\"type\":\"system\",\"subtype\":\"turn_duration\"}\n",
        PROMPT,
    )
}

pub fn renderer_with(
    f: &Fixture,
    name: &str,
    mode: &str,
    before: String,
    transcript: &str,
    prompt: &str,
) -> PathBuf {
    let root = f.root.path().join(name);
    fs::create_dir(&root).unwrap();
    for (file, bytes) in [
        ("before", before),
        ("empty", view("", false)),
        ("stashed", view("", true)),
        ("own", view(prompt, !matches!(mode, "fresh" | "swallow"))),
        (
            "after",
            view(
                if matches!(mode, "never" | "fresh") {
                    ""
                } else {
                    "js"
                },
                mode == "never",
            ),
        ),
        ("transcript", transcript.into()),
        ("mode", mode.into()),
    ] {
        fs::write(root.join(file), bytes).unwrap();
    }
    let script = f.root.path().join("idle-renderer.py");
    fs::write(&script, r#"import json, os, pathlib, signal, sys, time, tty
signal.alarm(int(sys.argv[2]) if len(sys.argv) > 2 else 600)
tty.setraw(0)
root = pathlib.Path(sys.argv[1])
mode = (root / 'mode').read_text()
def render(name):
    os.write(1, ('\x1b[?2004h\x1b[2J\x1b[32;1H' + (root/name).read_text().replace('\n','\r\n')).encode())
def event(name):
    with (root/'events').open('a') as out: out.write(name+'\n')
def transcript():
    return pathlib.Path((root/'record-path').read_text()) if (root/'record-path').exists() else root/'transcript'
def record(content):
    with transcript().open('a') as out:
        row = {'type':'user','message':{'content':content}}
        if (root/'native-sid').exists():
            row.update(sessionId=(root/'native-sid').read_text(), uuid=(root/'native-uuid').read_text())
        if (root/'queued-row').exists():
            row.update(type='attachment', attachment={'type':'queued_command','prompt':content,
                'commandMode':'prompt','origin':{'kind':'human'},'humanTurn':True})
            row.pop('message', None)
            if isinstance(content,str) and content.startswith('foreign '): row['uuid'] += '-foreign'
        out.write(json.dumps(row)+'\n')
def queue_record(operation, content, suffix, native_uuid=None):
    row={'type':'queue-operation','operation':operation,'content':content}
    if operation == 'remove': row['reason']='absorbed_mid_turn'
    if (root/'native-sid').exists():
        row.update(sessionId=(root/'native-sid').read_text(), uuid=(native_uuid or (root/'native-uuid').read_text())+'-'+suffix)
    with transcript().open('a') as out: out.write(json.dumps(row)+'\n')
def absorb_foreign(where):
    content='foreign absorbed '+where
    queue_record('enqueue',content,'foreign-'+where+'-enqueue')
    queue_record('remove',content,'foreign-'+where+'-absorbed')
render('before')
(root/'ready').write_text('ready')
if mode == 'fresh':
    while not (root/'release').exists(): time.sleep(0.01)
    render('empty')
    (root/'composer-ready').write_text('ready')
pending = b''
held_queue = []
answers = root/'answer-turns'
answer_number = 0
while True:
    chunk = os.read(0, 65536)
    with (root/'received').open('ab') as out: out.write(chunk)
    pending += chunk
    if pending.startswith(b'\x12'):
        if (root/'body').exists(): (root/'body').write_text((root/'body').read_text()+' changed by person')
        render('tampered'); pending=pending[1:]
    if pending.startswith(b'\x13'):
        if (root/'inflight').exists():
            state=json.loads(pathlib.Path((root/'inflight').read_text()).read_text())
            (root/'phase-at-stash').write_text(state['managed_submission']['phase'])
        if (root/'draft-bytes').exists(): (root/'draft-bytes').rename(root/'draft-stash')
        if (root/'draft-chip').exists(): (root/'draft-chip').rename(root/'draft-stash-chip')
        event('C-s'); pending=pending[1:]; render('stashed')
    if pending.startswith(b'\x1b[200~') and b'\x1b[201~' in pending:
        body, pending = pending[6:].split(b'\x1b[201~',1)
        (root/'body').write_bytes(body); event('paste')
        render('own' if mode != 'own_race' else 'before')
    if b'\x15' in pending:
        event('clear'); render('empty'); pending=pending.replace(b'\x15', b'')
    if b'\r' in pending:
        event('Enter')
        if mode == 'swallow' and not (root/'swallowed').exists():
            (root/'swallowed').write_text('1'); pending=b''; continue
        body=(root/'body').read_text()
        if mode == 'startup' and not body:
            pending=b''; render('after'); continue
        if (root/'unabsorbed').exists():
            row={'type':'queue-operation','operation':'enqueue','content':body}
            if (root/'native-sid').exists(): row['sessionId']=(root/'native-sid').read_text()
            with transcript().open('a') as out: out.write(json.dumps(row)+'\n')
            pending=b''; render('after'); continue
        if (root/'foreign-absorbed-before').exists(): absorb_foreign('before')
        if (root/'queue-mode').exists():
            queue_mode=(root/'queue-mode').read_text()
            batch=[(body,(root/'native-uuid').read_text())]
            if (root/'defer-two-enqueues').exists():
                held_queue.extend(batch)
                if len(held_queue) < 2:
                    render('after'); pending=b''; continue
                batch=held_queue[:]; held_queue.clear()
            for item,native_uuid in batch:
                queue_record('enqueue',item,'enqueue',native_uuid)
                if (root/'duplicate-enqueue').exists(): queue_record('enqueue',item,'duplicate-enqueue',native_uuid)
                if queue_mode == 'command-before': record(item)
                queue_record('remove',item,'absorbed',native_uuid)
                if queue_mode == 'command-after': record(item)
                if (root/'duplicate-absorption').exists(): queue_record('remove',item,'duplicate-absorbed',native_uuid)
            if (root/'foreign-absorbed-after').exists(): absorb_foreign('after')
            (root/'queue-recorded').write_text('done')
            render('after'); pending=b''; continue
        if (root/'compact-before-command').exists():
            row={'type':'user','isCompactSummary':True,'message':{'content':body}}
            if (root/'native-sid').exists(): row.update(sessionId=(root/'native-sid').read_text(),uuid=(root/'native-uuid').read_text()+'-summary')
            with transcript().open('a') as out: out.write(json.dumps(row)+'\n')
        if (root/'foreign-before').exists(): record('foreign before expected')
        if (root/'foreign-same').exists(): body += '\nforeign input on the same row'
        if mode == 'foreign': record('foreign before expected')
        if mode == 'wrapped': record('\n\n<pasted_content id="a17f">\n'+body+'\n</pasted_content id="a17f">\n')
        elif mode == 'mixed': record([{'type':'text','text':body},{'type':'tool_result','content':'x'}])
        else: record(body)
        if (root/'foreign-after').exists(): record('foreign after expected')
        if (root/'foreign-absorbed-after').exists(): absorb_foreign('after')
        if (root/'draft-stash').exists(): (root/'draft-stash').rename(root/'draft-bytes')
        if (root/'draft-stash-chip').exists(): (root/'draft-stash-chip').rename(root/'draft-chip')
        render('after'); pending=b''
        if answers.exists():
            answer_number += 1
            # Leave the renderer's evidence before publishing the rows to the observer.
            event('answer-and-end')
            with transcript().open('a') as out:
                out.write(answers.read_text().replace('{n}', str(answer_number)))
"#).unwrap();
    let command = format!("exec python3 {} {}", quote(&script), quote(&root));
    let pane = f.tmux(&[
        "new-session",
        "-d",
        "-P",
        "-F",
        "#{pane_id}",
        "-s",
        name,
        "-x",
        "160",
        "-y",
        "40",
        &command,
    ]);
    f.tmux(&["set-window-option", "-t", &pane, "window-size", "manual"]);
    f.tmux(&["resize-window", "-t", &pane, "-x", "160", "-y", "40"]);
    wait("renderer-started", || root.join("ready").exists());
    if mode != "fresh" {
        wait("renderer-capture", || {
            !f.tmux(&["capture-pane", "-p", "-t", &pane])
                .trim()
                .is_empty()
        });
    }
    root
}
/// A composer showing `body` at the prompt, as the frame renderer draws it.
pub fn screen(body: &str) -> String {
    format!(
        "{}\n❯\u{a0}{}\n{}\n  ⏵⏵ bypass permissions on (shift+tab to cycle)\n",
        "─".repeat(160),
        body.replace('\n', "\n  "),
        "─".repeat(160)
    )
}

/// A real pane that draws `before`, records the first payload of `frame`'s length, then draws
/// `own`; each Enter is counted and draws `after`. Returns the pane id.
pub fn frame_renderer(
    f: &Fixture,
    name: &str,
    frame: &str,
    before: &str,
    own: &str,
    after: &str,
) -> String {
    let root = f.root.path().join(name);
    fs::create_dir(&root).unwrap();
    for (file, content) in [
        ("expected", frame),
        ("before", before),
        ("own", own),
        ("after", after),
    ] {
        fs::write(root.join(file), content).unwrap();
    }
    let script = f.root.path().join("frame-renderer.py");
    fs::write(
        &script,
        r#"import os, pathlib, select, sys, tty
tty.setraw(0)
root = pathlib.Path(sys.argv[1])
def render(name):
    os.write(1, ('\x1b[?2004h\x1b[2J\x1b[1;1H' + (root / name).read_text().replace('\n', '\r\n')).encode())
render('before')
(root / 'ready').write_text('ready')
pending = b''
payload = False
while True:
    if not select.select([0], [], [], .01)[0]:
        continue
    chunk = os.read(0, 65536)
    with (root / 'received').open('ab') as out:
        out.write(chunk)
    pending += chunk
    if not payload:
        expected = (root / 'expected').read_bytes()
        pasted = pending.startswith(b'\x1b[200~')
        size = len(expected) + (12 if pasted else 0)
        if len(pending) < size:
            continue
        sent, pending = pending[:size], pending[size:]
        (root / 'frame').write_bytes(sent[6:-6] if pasted else sent)
        (root / 'kind').write_text('paste' if pasted else 'literal')
        with (root / 'payloads').open('ab') as out:
            out.write(b'x')
        payload = True
        render('own')
    for byte in pending:
        if byte == 13:
            with (root / 'enters').open('ab') as out:
                out.write(b'x')
            render('after')
    pending = b''
"#,
    )
    .unwrap();
    let command = format!("exec python3 {} {}", quote(&script), quote(&root));
    let pane = f.tmux(&[
        "new-session",
        "-d",
        "-P",
        "-F",
        "#{pane_id}",
        "-s",
        name,
        "-x",
        "160",
        "-y",
        "40",
        &command,
    ]);
    f.tmux(&["set-window-option", "-t", &pane, "window-size", "manual"]);
    f.wait_ready(name);
    wait("frame-renderer", || {
        f.tmux(&["capture-pane", "-p", "-t", &pane])
            .contains("bypass permissions")
    });
    pane
}

pub fn events(root: &Path) -> Vec<String> {
    fs::read_to_string(root.join("events"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// A fresh pane gets no key, and no attempt is claimed, before its input box is drawn; then the
/// managed attempt pastes and enters once, whether or not the channel may stash.
#[test]
fn fresh_pane_waits_before_one_submission_on_listed_and_unlisted_channels() {
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::claude_tui::busy_inject::StashChannelGuard;
    use crate::services::claude_tui::submission_fence::IdleStashContext;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Attempt {
        session: String,
        channel: u64,
        root: PathBuf,
        claimed: AtomicUsize,
        outcomes: Mutex<Vec<InputRun>>,
    }
    impl SubmissionFence for Attempt {
        fn before_first_payload(&self) -> Result<(), PreSubmitPersistenceRefused> {
            panic!("the managed attempt claims through its idle fence")
        }
        fn refusal(&self) -> Option<PreSubmitPersistenceRefused> {
            None
        }
        fn idle_stash_context(&self) -> Option<IdleStashContext> {
            Some(IdleStashContext {
                channel: self.channel,
                target: self.session.clone(),
                available: true,
            })
        }
        fn idle_stash_admits(&self, target: &str) -> bool {
            target == self.session
        }
        fn claim_idle_stash(&self, _: &str) -> Result<(), PreSubmitPersistenceRefused> {
            assert!(
                self.root.join("composer-ready").exists(),
                "payload preceded readiness"
            );
            self.claimed.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }
    impl guarded_outcome::Owner for Attempt {
        fn started(&self) {}
        fn finished(&self, run: &InputRun) {
            self.outcomes.lock().unwrap().push(run.clone());
        }
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let f = Fixture::after_shared_test_env_lock();
    let shim = f.root.path().join("tmux");
    let original = fs::read_to_string(&shim).unwrap();
    for listed in [true, false] {
        for (i, fault) in ["unpainted", "partial", "banner"].into_iter().enumerate() {
            let channel = 6_899_950 + i as u64 + if listed { 0 } else { 10 };
            let _listed = StashChannelGuard::new(if listed { channel } else { channel + 100 });
            let name = format!("fresh-{listed}-{fault}");
            let before = match fault {
                "partial" => "❯ \n",
                "banner" => "Ready for input (type message + Enter)\n",
                _ => "Claude is starting…\n",
            };
            let root = renderer_with(
                &f,
                &name,
                "fresh",
                before.into(),
                "{\"type\":\"system\",\"subtype\":\"turn_duration\"}\n",
                PROMPT,
            );
            // The first draft capture lets the renderer draw its input box.
            let hook = format!(
                "capture=0; escapes=0\nfor arg in \"$@\"; do\n case \"$arg\" in capture-pane) capture=1;; -e) escapes=1;; esac\ndone\n\
                 if [ \"$capture\" = 1 ] && [ ! -f {release} ]; then\n\
                  {real} -L {socket} -f /dev/null \"$@\"\n touch {release}\n\
                  polls=0\n while [ ! -f {ready} ]; do\n\
                   polls=$((polls + 1))\n [ \"$polls\" -lt 400 ] || exit 1\n sleep 0.01\n done\n exit 0\nfi\n",
                release = quote(&root.join("release")),
                ready = quote(&root.join("composer-ready")),
                real = quote(&f.real),
                socket = f.socket,
            );
            fs::write(
                &shim,
                original.replacen("#!/bin/sh\n", &format!("#!/bin/sh\n{hook}"), 1),
            )
            .unwrap();
            let transcript = root.join("transcript");
            let attempt = Arc::new(Attempt {
                session: name.clone(),
                channel,
                root: root.clone(),
                claimed: AtomicUsize::new(0),
                outcomes: Mutex::new(Vec::new()),
            });
            crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
                &name,
                crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
                    runtime_kind: RuntimeHandoffKind::ClaudeTui,
                    output_path: transcript.display().to_string(),
                    relay_output_path: None,
                    input_fifo_path: None,
                    session_id: None,
                    last_offset: 0,
                    relay_last_offset: None,
                },
            );
            crate::services::claude_tui::readiness::test_support::pre_source(&name, &transcript);
            let token = Arc::new(CancelToken::new());
            let (stop, stopped) = std::sync::mpsc::channel();
            let timer_token = token.clone();
            let timer = std::thread::spawn(move || {
                if stopped.recv_timeout(Duration::from_secs(4)).is_err() {
                    timer_token
                        .cancelled
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                }
            });
            let result = guarded_outcome::with_owner(Some(attempt.clone()), || {
                with_scope(Some(attempt.clone()), || {
                    crate::services::claude_tui::input::send_prompt_with_readiness(
                        &name,
                        PROMPT,
                        PromptReadinessKind::FreshTurn,
                        Some(&token),
                    )
                })
            });
            let _ = stop.send(());
            timer.join().unwrap();
            eprintln!(
                "fresh entry listed={listed} fault={fault} effects={:?} result={result:?}",
                events(&root)
            );
            assert!(result.is_ok(), "listed={listed}, fault={fault}: {result:?}");
            assert_eq!(*attempt.outcomes.lock().unwrap(), [InputRun::Applied]);
            assert_eq!(attempt.claimed.load(Ordering::SeqCst), 1);
            wait("fresh-submit", || {
                events(&root).contains(&"Enter".to_string())
            });
            assert_eq!(events(&root), ["paste", "Enter"], "{name}");
            assert_eq!(fs::read_to_string(root.join("body")).unwrap(), PROMPT);
            fs::write(&shim, &original).unwrap();
        }
    }
}

/// A fresh pane that swallows the first Enter keeps the pasted prompt and gets no second Enter:
/// the one submission reads nothing after a key, so it cannot notice this case.
#[test]
fn fresh_swallowed_enter_preserves_payload_and_never_retries() {
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::claude_tui::submission_fence::IdleStashContext;
    struct Attempt(String);
    impl SubmissionFence for Attempt {
        fn before_first_payload(&self) -> Result<(), PreSubmitPersistenceRefused> {
            panic!("the managed attempt claims through its idle fence")
        }
        fn refusal(&self) -> Option<PreSubmitPersistenceRefused> {
            None
        }
        fn idle_stash_context(&self) -> Option<IdleStashContext> {
            Some(IdleStashContext {
                channel: 6_899_980,
                target: self.0.clone(),
                available: true,
            })
        }
        fn idle_stash_admits(&self, target: &str) -> bool {
            target == self.0
        }
        fn claim_idle_stash(&self, _: &str) -> Result<(), PreSubmitPersistenceRefused> {
            Ok(())
        }
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let f = Fixture::after_shared_test_env_lock();
    for managed in [false, true] {
        let name = format!("fresh-swallow-{managed}");
        let root = renderer_with(
            &f,
            &name,
            "swallow",
            view("", false),
            "{\"type\":\"system\",\"subtype\":\"turn_duration\"}\n",
            PROMPT,
        );
        crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
            &name,
            crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::ClaudeTui,
                output_path: root.join("transcript").display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: None,
                last_offset: 0,
                relay_last_offset: None,
            },
        );
        crate::services::claude_tui::readiness::test_support::pre_source(
            &name,
            &root.join("transcript"),
        );
        let send = || {
            crate::services::claude_tui::input::send_prompt_with_readiness(
                &name,
                PROMPT,
                PromptReadinessKind::FreshTurn,
                None,
            )
        };
        let result = if managed {
            with_scope(Some(Arc::new(Attempt(name.clone()))), send)
        } else {
            send()
        };
        assert!(result.is_ok(), "managed={managed}: {result:?}");
        wait("swallowed-enter", || root.join("swallowed").exists());
        // Submission has returned. Send a marker through the same pane input stream so
        // the renderer has recorded every preceding byte when the marker arrives.
        let barrier = "[fixture input barrier]";
        f.tmux(&["send-keys", "-t", &format!("={name}:"), "-l", barrier]);
        let received = root.join("received");
        wait("pane input barrier", || {
            fs::read(&received).is_ok_and(|bytes| bytes.ends_with(barrier.as_bytes()))
        });
        assert_eq!(events(&root), ["paste", "Enter"], "managed={managed}");
        assert_eq!(fs::read_to_string(root.join("body")).unwrap(), PROMPT);
        let sent = [
            b"\x1b[200~".as_slice(),
            PROMPT.as_bytes(),
            b"\x1b[201~\r",
            barrier.as_bytes(),
        ]
        .concat();
        assert_eq!(
            fs::read(&received).unwrap(),
            sent,
            "managed={managed}: one paste and one Enter, no cleanup key"
        );
        let pane = f.tmux(&["capture-pane", "-p", "-t", &format!("={name}:")]);
        assert!(pane.contains("prepared question"), "{pane}");
        let transcript = fs::read_to_string(root.join("transcript")).unwrap();
        assert!(!transcript.contains("\"user\""), "{transcript}");
        assert!(!composer_lock::draft_guarded(&name));
    }
}

#[cfg(test)]
#[path = "first_key_gate_tests.rs"]
mod first_key_gate;

/// A warm write under `token`'s receipt sink on a scripted idle pane; with `stop`, a stop decides
/// while the writer reads the composer, after its cancel check. Returns the payload writes.
pub fn gated_warm_write(token: &Arc<CancelToken>, stop: bool) -> Vec<String> {
    use crate::services::provider::cancel_token_claude_interrupt::StopCancel;
    let tmux = ScriptedTmux::new(&view("", false));
    crate::services::claude_tui::readiness::test_support::idle_fixture("gated-warm");
    let stopper = stop.then(|| {
        let (held, go) = tmux.hold_first("capture-pane");
        let token = token.clone();
        std::thread::spawn(move || {
            wait("the writer reads the composer", || held.exists());
            let decided = StopCancel::decide(Some(token), "!stop".into());
            fs::write(go, "").unwrap();
            matches!(decided, StopCancel::Published(_))
        })
    });
    let sent = guarded_outcome::with_receipt_sink(Some(token), || {
        super::super::send_warm_followup_owned("gated-warm", "gated question", None)
    });
    if let Some(stopper) = stopper {
        assert!(stopper.join().unwrap(), "the stop published main's cancel");
        assert!(sent.is_err(), "a stopped write reports no submit: {sent:?}");
    }
    tmux.sends()
}

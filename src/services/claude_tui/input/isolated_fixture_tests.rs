use crate::services::tui_input::test_support::Fixture;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const PROMPT: &str = "[User: test]\nprepared question";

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

fn events_in(file: &Path) -> Vec<String> {
    let text = fs::read_to_string(file).unwrap_or_default();
    text.lines().map(str::to_string).collect()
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

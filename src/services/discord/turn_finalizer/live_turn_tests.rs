use super::*;
use serde_json::json;
use std::io::Write;

const ROWS_WRITTEN_AT_FIRST: usize = 2;

struct Transcript {
    _dir: tempfile::TempDir,
    run: Run,
    later: Vec<Value>,
}

fn rows(rows: &[Value]) -> String {
    rows.iter().map(|row| format!("{row}\n")).collect()
}

fn claude() -> (Vec<Value>, Vec<Value>, Vec<Value>) {
    let assistant = |id: &str, block: Value| {
        json!({"type":"assistant","uuid":id,"sessionId":"native","timestamp":"2026-12-25T01:00:05Z",
            "message":{"id":id,"role":"assistant","content":[block]}})
    };
    let before = vec![assistant(
        "previous",
        json!({"type":"text","text":"previous turn"}),
    )];
    let input = vec![
        json!({"type":"user","uuid":"own","sessionId":"native","timestamp":"2026-12-25T01:00:00Z",
        "message":{"role":"user","content":"question"}}),
    ];
    let work = vec![
        assistant("one", json!({"type":"text","text":"first part"})),
        assistant(
            "two",
            json!({"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"ls"}}),
        ),
        json!({"type":"user","uuid":"three","sessionId":"native","timestamp":"2026-12-25T01:00:07Z",
            "message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"toolu_1","content":"listing"}]}}),
        assistant("four", json!({"type":"text","text":"second part 한글"})),
    ];
    (before, input, work)
}

fn codex() -> (Vec<Value>, Vec<Value>, Vec<Value>) {
    let event = |payload: Value| json!({"type":"event_msg","timestamp":"2026-12-25T01:00:00Z","payload":payload});
    let item = |payload: Value| json!({"type":"response_item","timestamp":"2026-12-25T01:00:05Z","payload":payload});
    let message = |role: &str, kind: &str, text: &str| {
        item(json!({"type":"message","role":role,"content":[{"type":kind,"text":text}]}))
    };
    let before = vec![
        event(json!({"type":"task_started","turn_id":"previous"})),
        message("assistant", "output_text", "previous turn"),
        event(
            json!({"type":"task_complete","turn_id":"previous","last_agent_message":"previous turn"}),
        ),
    ];
    let input = vec![
        event(json!({"type":"task_started","turn_id":"ours"})),
        json!({"type":"turn_context","payload":{"turn_id":"ours","model":"gpt-native"}}),
        message("user", "input_text", "question"),
    ];
    let work = vec![
        message("assistant", "output_text", "first part"),
        item(
            json!({"type":"function_call","name":"shell","call_id":"call_1","arguments":"{\"command\":[\"ls\"]}"}),
        ),
        item(json!({"type":"function_call_output","call_id":"call_1","output":"listing"})),
        message("assistant", "output_text", "second part 한글"),
    ];
    (before, input, work)
}

fn transcript(provider: &str) -> Transcript {
    let (before, input, mut work) = if provider == "codex" {
        codex()
    } else {
        claude()
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("native.jsonl");
    let head = rows(&before);
    let opened = head.clone() + &rows(&input);
    let row = opened.len() - rows(&input[input.len() - 1..]).len();
    let later = work.split_off(ROWS_WRITTEN_AT_FIRST);
    std::fs::write(&path, opened.clone() + &rows(&work)).unwrap();
    let meta = path.metadata().unwrap();
    let (dev, ino) = crate::services::tui_o::shadow::capture::file_identity(&meta);
    let offset = if provider == "codex" { 0 } else { head.len() };
    let run = Run {
        source: Source {
            target: Value::Null,
            provider: provider.into(),
            session_id: "native".into(),
            transcript: path,
            file: [dev, ino],
            offset: offset as u64,
            binding_watermark: None,
        },
        row: row as u64,
        start: opened.len() as u64,
        end: None,
    };
    Transcript {
        _dir: dir,
        run,
        later,
    }
}

fn append(path: &std::path::Path, bytes: &[u8]) {
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(bytes).unwrap();
}

impl Transcript {
    fn turn(self) -> (tempfile::TempDir, RunningTurn) {
        let turn = RunningTurn {
            channel: 42,
            message: 43,
            turn_id: "discord:42:43".into(),
            execution: json!({"user_text":"question","started_at":"2026-12-25 10:00:00"}),
            run: Some(self.run),
        };
        (self._dir, turn)
    }
}

#[test]
fn a_running_turn_reads_like_its_finished_record_and_resumes_after_a_known_revision() {
    for provider in ["claude", "codex"] {
        let transcript = transcript(provider);
        let later = rows(&transcript.later);
        let split = later.find('한').unwrap() + 1;
        let slot = Mutex::default();
        let events = |live: &LiveTranscriptView| live.turn.events.as_array().unwrap().clone();
        let start = transcript.run.start;
        let path = transcript.run.source.transcript.clone();
        let (_dir, turn) = transcript.turn();
        let read = |slot: &Mutex<Option<Slot>>, after| turn.view(provider, slot, after).unwrap();

        let first = read(&slot, None);
        assert_eq!(
            (first.status, first.partial, first.turn.turn_id.as_str()),
            ("running", false, "discord:42:43")
        );
        assert_eq!(first.turn.user_message, "question");
        assert_eq!(first.turn.assistant_message, "first part", "{provider}");
        let tool = |event: &Value| event["kind"] == "tool_use";
        assert_eq!(events(&first).iter().filter(|e| tool(e)).count(), 1);

        append(&path, &later.as_bytes()[..split]);
        let torn = read(&slot, Some(first.revision));
        assert!(torn.partial && torn.revision > first.revision, "{provider}");
        append(&path, &later.as_bytes()[split..]);
        let rest = read(&slot, Some(torn.revision));
        let whole = read(&slot, None);
        assert!(rest.partial && !whole.partial && rest.revision > torn.revision);
        assert_eq!(
            [events(&first), events(&torn), events(&rest)].concat(),
            events(&whole),
            "{provider}"
        );
        assert_eq!(rest.turn.assistant_message, whole.turn.assistant_message);
        assert!(whole.turn.assistant_message.contains("second part 한글"));
        assert!(!json!(whole).to_string().contains("previous turn"));
        let same = read(&slot, Some(whole.revision));
        assert!(same.partial && events(&same).is_empty());
        for unknown in [0, start + 1, whole.revision + 1] {
            let full = read(&slot, Some(unknown));
            assert!(!full.partial, "{provider}: {unknown}");
            assert_eq!(events(&full), events(&whole));
        }
        let restarted = read(&Mutex::default(), Some(torn.revision));
        assert!(!restarted.partial, "{provider}");
        assert_eq!(events(&restarted), events(&whole), "{provider}");
    }
}

#[test]
fn a_hundred_viewers_read_each_transcript_change_once() {
    let transcript = transcript("claude");
    let slot = Mutex::default();
    let view = |expected: usize| {
        std::thread::scope(|scope| {
            for _ in 0..100 {
                scope.spawn(|| transcript.run.read(&slot, None).unwrap());
            }
        });
        assert_eq!(lock(&slot).as_ref().unwrap().marks.len(), expected);
    };
    view(2);
    append(
        &transcript.run.source.transcript,
        rows(&transcript.later).as_bytes(),
    );
    view(3);
}

#[test]
fn a_replaced_transcript_is_refused_instead_of_mixed() {
    let transcript = transcript("claude");
    let slot = Mutex::default();
    transcript.run.read(&slot, None).unwrap();
    let path = &transcript.run.source.transcript;
    let next = path.with_extension("next");
    std::fs::write(&next, std::fs::read(path).unwrap()).unwrap();
    std::fs::rename(&next, path).unwrap();
    assert!(transcript.run.read(&slot, None).is_err());
}

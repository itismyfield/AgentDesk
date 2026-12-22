//! The Codex readiness judgment against the captured 0.169.0 timeline, and the signals that must
//! never read as ready.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde_json::{Value, json};

use super::*;
use crate::services::tui_prompt_dedupe::binding_context::{PreparedIncarnation, tests as support};

/// One Codex execution: its canonical launch context and a folder for its rollouts.
struct World {
    ctx: BindingContext,
    dir: tempfile::TempDir,
    _tmux: crate::config::TestEnvVarGuard,
    _env: [crate::config::TestEnvVarGuard; 2],
    _root: tempfile::TempDir,
}

impl World {
    /// An execution whose launch context was created at `floor`.
    fn launched(floor: DateTime<Utc>) -> Self {
        let (root, env) = support::fixture();
        let tmux = support::fake_tmux(root.path());
        let ctx = Self::context(floor);
        Self {
            ctx,
            dir: tempfile::tempdir().unwrap(),
            _tmux: tmux,
            _env: env,
            _root: root,
        }
    }

    /// Another execution's canonical context under the same runtime root.
    fn context(floor: DateTime<Utc>) -> BindingContext {
        let mut ctx = support::prepared().context;
        ctx.provider = "codex".into();
        ctx.execution_nonce = uuid::Uuid::new_v4().simple().to_string();
        ctx.created_at = floor;
        PreparedIncarnation::create(ctx).unwrap().context
    }

    fn rollout(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn judge(&self, path: &Path) -> Verdict {
        self.judge_with(path, HostLiveness::Live, Descendants::NoneObserved)
    }

    fn judge_with(&self, path: &Path, liveness: HostLiveness, children: Descendants) -> Verdict {
        decide(
            Pane {
                liveness,
                nonce: Some(self.ctx.execution_nonce.clone()),
                floor: Some(self.ctx.created_at),
                source: path.to_path_buf(),
                children: &|| children,
            },
            Utc::now(),
        )
    }
}

fn append(path: &Path, record: &Value) {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(file, "{record}").unwrap();
}

fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn event(at: DateTime<Utc>, kind: &str, turn: Option<&str>) -> Value {
    json!({"timestamp": stamp(at), "type": "event_msg",
        "payload": {"type": kind, "turn_id": turn, "root_turn_id": turn}})
}

/// A record a running turn writes.
fn item(at: DateTime<Utc>) -> Value {
    json!({"timestamp": stamp(at), "type": "response_item", "payload": {"type": "message",
        "role": "assistant", "content": [{"type": "output_text", "text": "x"}]}})
}

/// A launch an hour ago, and the seconds after it.
fn clock() -> (DateTime<Utc>, impl Fn(i64) -> DateTime<Utc>) {
    let floor = Utc::now() - Duration::hours(1);
    (floor, move |seconds| floor + Duration::seconds(seconds))
}

fn time(value: &Value) -> DateTime<Utc> {
    value.as_str().unwrap().parse().unwrap()
}

/// Replays each captured run in the order its records and hooks arrived, judging after each.
#[test]
fn the_captured_0_169_timeline_is_judged_step_by_step() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/hook_payload/codex-0.169.0.json"
    ))
    .unwrap();
    let open = "busy_open_turn";
    let expected = [
        (
            "tui_bypass_startup_clear_abort",
            // Turn 1: start record, SessionStart, UserPromptSubmit, Stop, end record.
            // After /clear, turn 2 the same; turn 3 is interrupted and fires no Stop.
            vec![
                open,
                open,
                open,
                "idle_stop_hook",
                "idle",
                open,
                open,
                open,
                "idle_stop_hook",
                "idle",
                open,
                open,
                "idle",
            ],
        ),
        // A turn the model failed: its end record alone, no Stop.
        ("tui_bypass_model_error", vec![open, open, open, "idle"]),
    ];
    for (name, labels) in expected {
        let runs = fixture["runs"].as_array().unwrap();
        let run = runs.iter().find(|run| run["name"] == name).unwrap();
        // The capture is moved to an hour ago so its hooks lie inside a live execution.
        let shift = Utc::now() - Duration::hours(1) - time(&run["launched_at"]);
        let world = World::launched(time(&run["launched_at"]) + shift);
        let events = run["events"].as_array().unwrap();
        let rollout = |payload: &Value| {
            let named = Path::new(payload["transcript_path"].as_str().unwrap());
            world.rollout(named.file_name().unwrap().to_str().unwrap())
        };
        let mut steps: Vec<(DateTime<Utc>, PathBuf, Option<&Value>, &Value)> = Vec::new();
        for hook in events {
            let at = time(&hook["received_at"]) + shift;
            steps.push((at, rollout(&hook["payload"]), Some(hook), &hook["payload"]));
        }
        for record in run["rollout_turn_records"].as_array().unwrap() {
            let turn = &record["payload"]["turn_id"];
            let hook = events
                .iter()
                .find(|hook| hook["payload"]["turn_id"] == *turn);
            let path = rollout(&hook.expect("a hook names the record's turn")["payload"]);
            steps.push((time(&record["timestamp"]) + shift, path, None, record));
        }
        steps.sort_by_key(|step| step.0);
        let mut judged = Vec::new();
        for (at, path, hook, body) in steps {
            match hook {
                Some(hook) => {
                    let kind = match hook["event"].as_str().unwrap() {
                        "Stop" => HookEventKind::Stop,
                        "UserPromptSubmit" => HookEventKind::UserPromptSubmit,
                        _ => HookEventKind::SessionStart,
                    };
                    let mut payload = body.clone();
                    payload["transcript_path"] = json!(path);
                    note_hook(true, "codex", &kind, &payload, Some(&world.ctx), Some(at));
                }
                None => {
                    let mut record = body.clone();
                    record["timestamp"] = json!(stamp(at));
                    append(&path, &record);
                }
            }
            judged.push(match world.judge(&path) {
                Verdict::Idle(proof) if proof.tier == Tier::Record => "idle",
                Verdict::Idle(_) => "idle_stop_hook",
                Verdict::Busy(Busy::OpenTurn(_)) => open,
                verdict => panic!("{name}: unexpected {verdict:?}"),
            });
        }
        assert_eq!(judged, labels, "{name}");
    }
}

#[test]
fn what_proves_no_end_is_never_ready() {
    let (floor, at) = clock();
    let world = World::launched(floor);
    let ended = [
        event(at(1), "task_started", Some("t1")),
        event(at(2), "task_complete", Some("t1")),
    ];
    let write = |name: &str, records: &[Value]| {
        let path = world.rollout(name);
        records.iter().for_each(|record| append(&path, record));
        path
    };
    let live = |path: &Path| world.judge(path);

    let path = write("ended.jsonl", &ended);
    assert!(matches!(live(&path), Verdict::Idle(proof) if proof.tier == Tier::Record));
    let gone = world.judge_with(&path, HostLiveness::DeadOrAbsent, Descendants::NoneObserved);
    assert_eq!(gone, Verdict::Gone);
    let unread = world.judge_with(&path, HostLiveness::ProbeError, Descendants::NoneObserved);
    assert_eq!(unread, Verdict::Unknown(Why::ProbeError));

    let missing = world.rollout("missing.jsonl");
    assert_eq!(live(&missing), Verdict::Unknown(Why::NoRollout));
    let archived = world.rollout("archived.jsonl");
    fs::write(world.rollout("archived.jsonl.zst"), b"zst").unwrap();
    assert_eq!(live(&archived), Verdict::Unknown(Why::SourceArchived));

    let unstarted = write("unstarted.jsonl", &[item(at(1))]);
    assert_eq!(live(&unstarted), Verdict::Unknown(Why::NoTurn));
    // The turn's own end, then an end that names no turn.
    let unnamed = write("unnamed.jsonl", &ended);
    append(&unnamed, &event(at(3), "task_complete", None));
    assert_eq!(live(&unnamed), Verdict::Unknown(Why::Unreadable));
    // A start line Codex has not finished writing.
    let torn = write("torn.jsonl", &ended);
    let mut file = fs::OpenOptions::new().append(true).open(&torn).unwrap();
    file.write_all(b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_sta")
        .unwrap();
    assert_eq!(live(&torn), Verdict::Unknown(Why::Unreadable));
}

#[test]
fn cleanup_collaboration_tracks_pending_calls_and_only_settles_their_agents() {
    let (floor, at) = clock();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout.jsonl");
    let record = |kind, payload: Value| {
        append(
            &path,
            &json!({"type":kind,"timestamp":at(1),"payload":payload}),
        );
    };
    let call = |name, id, arguments: Value| {
        record(
            "response_item",
            json!({"type":"function_call","name":name,
            "call_id":id,"arguments":arguments.to_string()}),
        );
    };
    let output = |id, body: Value| {
        record(
            "response_item",
            json!({"type":"function_call_output","call_id":id,
            "output":body.to_string()}),
        );
    };
    call("collaboration.spawn_agent", "first", json!({}));
    output("foreign", json!({"error":"not ours"}));
    assert!(!cleanup_agents_clear(&path, floor));
    output("first", json!({"agent_id":"a"}));
    for (id, agent) in [("second", "b"), ("third", "c"), ("fourth", "d")] {
        call("spawn_agent", id, json!({}));
        output(id, json!({"agent_id":agent}));
    }
    call("collaboration.spawn_agent", "failed", json!({}));
    output("failed", json!({"error":"rejected"}));
    call("collaboration.spawn_agent", "empty", json!({}));
    record(
        "event_msg",
        json!({"type":"item_completed","item":{
            "type":"CollabAgentToolCall","id":"empty","agents_states":{}
        }}),
    );
    call(
        "collaboration.wait_agent",
        "wait",
        json!({"targets":["a","b","c","d"]}),
    );
    output(
        "wait",
        json!({"status":{"a":{"completed":"done"},"b":{"errored":"failed"},
        "c":"running","d":"interrupted"}}),
    );
    assert!(!cleanup_agents_clear(&path, floor));
    call("collaboration.close_agent", "close", json!({"target":"c"}));
    output("close", json!({"previous_status":"running"}));
    assert!(!cleanup_agents_clear(&path, floor));
    record(
        "event_msg",
        json!({"type":"sub_agent_activity","kind":"completed",
        "agent_thread_id":"d"}),
    );
    assert!(cleanup_agents_clear(&path, floor));

    call("collaboration.spawn_agent", "pending", json!({}));
    record(
        "event_msg",
        json!({"type":"item_completed","item":{
            "type":"CollabAgentToolCall","id":"pending","status":"in_progress","agents_states":{}
        }}),
    );
    assert!(!cleanup_agents_clear(&path, floor));
    output("pending", json!({"error":"rejected"}));
    assert!(cleanup_agents_clear(&path, floor));

    call("collaboration.spawn_agent", "late", json!({}));
    record(
        "event_msg",
        json!({"type":"item_completed","item":{
            "type":"CollabAgentToolCall","id":"late","agents_states":{}
        }}),
    );
    output("late", json!({"agent_id":"late-agent"}));
    assert!(!cleanup_agents_clear(&path, floor));
    call(
        "collaboration.close_agent",
        "close-late",
        json!({"target":"late-agent"}),
    );
    output("close-late", json!({"previous_status":"running"}));
    assert!(cleanup_agents_clear(&path, floor));
    call("collaboration.spawn_agent", "rejected", json!({}));
    record(
        "event_msg",
        json!({"type":"item_completed","item":{
            "type":"CollabAgentToolCall","id":"rejected","status":"failed"
        }}),
    );
    assert!(cleanup_agents_clear(&path, floor));
    call("collaboration.spawn_agent", "malformed", json!({}));
    output("malformed", json!({"agent_id":null}));
    assert!(!cleanup_agents_clear(&path, floor));
}

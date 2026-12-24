use super::*;
use crate::services::provider::CancelToken;
use crate::services::session_host;
use crate::services::tui_o::channel_policy::first_prompt_digest;
use crate::services::tui_prompt_dedupe::{
    self as dedupe, TuiRuntimeBinding, binding_context::PreparedIncarnation,
};
use adk_test_support::test_support::wait::{WAIT_CAP, await_within};

async fn scenario(boundary: Option<Step>, output: &str) {
    dedupe::reset_state_for_tests();
    tokio::time::pause();
    let Takeover {
        harness,
        io,
        tasks,
        _reserved: reserved,
    } = hosted_over_old(8_165_201).await;
    let channel = harness.channel_id;
    let candidate =
        test_override::with_channels(|boot| boot.unwrap().candidate(channel).unwrap().clone());
    let token = Arc::new(CancelToken::new());
    let admission = candidate
        .admit_first(
            channel,
            token.turn_nonce().unwrap(),
            "hi",
            "tmux-codex",
            || {
                ChannelBindingLog::new(channel, ShadowProvider::Codex)
                    .binding_events_since(channel, 0)
                    .map(|events| events.last().map_or(0, |e| e.seq))
            },
        )
        .unwrap();
    let prepared = PreparedIncarnation::prepare_pinned(
        "codex",
        "tmux-codex",
        Some(channel),
        None,
        false,
        Some(harness._runtime.path().canonicalize().unwrap()),
        (Some(first_prompt_digest("hi")), Some("legacy".into())),
    )
    .unwrap();
    candidate.attach_first_execution(&prepared.context, "hi", token.turn_nonce());
    let marker = PathBuf::from(session_host::session_temp_path("tmux-codex", "spawn_nonce"));
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(&marker, &prepared.context.execution_nonce).unwrap();
    crate::services::tmux_common::write_tmux_runtime_kind_marker("tmux-codex", CodexTui).unwrap();
    let (path, source) = rollout(&harness, "proved-first.jsonl", &prompted("s-codex"));
    let first = answer("first-output", "short answer");
    let ended = codex_line(
        serde_json::json!({"type":"event_msg", "timestamp":Utc::now().to_rfc3339(),
        "payload":{"type":"task_complete", "turn_id":"t1"}}),
    );
    if matches!(output, "before-bind" | "closed" | "growth") {
        append(&path, &first);
        if output == "closed" {
            append(&path, &ended);
        }
    }
    if output == "announced" {
        append(
            &path,
            &codex_line(serde_json::json!({"type":"event_msg", "payload":{
            "type":"item_completed", "turn_id":"t1", "item":{"type":"AgentMessage", "id":"first-output"}}})),
        );
    }
    if let Some(boundary) = boundary {
        let path = path.clone();
        let line = match output {
            "growth" => answer("second-output", "later answer"),
            _ => first.clone(),
        };
        test_hook::set(channel, boundary, move || {
            append(&path, &line);
            Ok(())
        });
    }
    dedupe::register_tmux_channel("tmux-codex", channel);
    dedupe::register_tmux_runtime_binding(
        "tmux-codex",
        TuiRuntimeBinding {
            runtime_kind: CodexTui,
            output_path: path.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some("s-codex".into()),
            last_offset: 0,
            relay_last_offset: None,
        },
    );
    if output == "after-bind" {
        append(&path, &first);
    }
    await_within(
        async {
            while adoption(channel) != Adoption::Committed {
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        },
        WAIT_CAP,
    )
    .await;
    assert_eq!(
        init_sources(&harness, channel),
        [(source.clone(), 0)],
        "{:?}",
        io.alarms.halted()
    );
    tokio::time::resume();
    if output == "announced" {
        assert!(
            harness.port.posts().is_empty(),
            "announced is not sealed or posted"
        );
        append(&path, &first);
    }
    let count = if matches!(output, "closed" | "growth") {
        2
    } else {
        1
    };
    await_within(
        async {
            while harness.port.posts().len() < count {
                tokio::task::yield_now().await;
            }
        },
        WAIT_CAP,
    )
    .await;
    let posts = harness.port.posts();
    assert_eq!(
        posts
            .iter()
            .filter(|body| body.as_str() == "short answer")
            .count(),
        1
    );
    if output == "growth" {
        assert_eq!(posts, ["short answer", "later answer"]);
    } else if output == "closed" {
        assert_eq!(posts.len(), 2, "one body and one existing turn summary");
        assert_ne!(posts[0], posts[1]);
        let records: Vec<serde_json::Value> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let stamp = |kind: &str| {
            let record = records
                .iter()
                .find(|v| v["payload"]["type"] == kind)
                .unwrap();
            chrono::DateTime::parse_from_rfc3339(record["timestamp"].as_str().unwrap()).unwrap()
        };
        let native_elapsed = stamp("task_complete").signed_duration_since(stamp("task_started"));
        assert!(
            (0..2000).contains(&native_elapsed.num_milliseconds()),
            "fixture native turn must complete under two seconds"
        );
    } else {
        assert_eq!(posts, ["short answer"]);
    }
    drop(admission);
    tokio::time::pause();
    restart_posts_nothing(&harness, tasks, &source).await;
    drop(reserved);
    dedupe::reset_state_for_tests();
}

#[test]
fn buffered_first_output_at_every_adoption_boundary_is_replayed_once() {
    for (point, boundary) in [
        ("before-bind", None),
        ("after-bind", None),
        ("after-judge", Some(Step::BeforeFence)),
        ("fence", Some(Step::AfterFence)),
        ("final", Some(Step::BeforeLock)),
        ("closed", None),
        ("announced", None),
        ("growth", Some(Step::BeforeLock)),
    ] {
        let root = crate::config::TestRuntimeRootGuard::new();
        dedupe::run_serial_test(async {
            scenario(boundary, point).await;
        });
        drop(root);
    }
}

use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::provider::CancelToken;
use crate::services::provider::native_stop::NativeUserPin;
use crate::services::session_host;
use crate::services::tui_prompt_dedupe::{self, TuiRuntimeBinding};
use serde_json::json;
use std::sync::Arc;

fn user(text: &str, id: &str) -> String {
    json!({"type":"user","uuid":id,"sessionId":"receipt-sid","message":{"role":"user","content":text}}).to_string()
}
fn binding(session: &str, path: &std::path::Path) {
    tui_prompt_dedupe::register_tmux_runtime_binding(
        session,
        TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: path.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some("receipt-sid".into()),
            last_offset: 0,
            relay_last_offset: None,
        },
    );
}
fn fresh(session: &str, path: &std::path::Path, prompt: &str, token: &CancelToken) {
    let receipt = crate::services::claude_tui::input::UserReceipt::before_fresh_for_test(
        session,
        prompt,
        &path.display().to_string(),
        "receipt-sid",
    )
    .unwrap();
    let sink = token.native_stop.receipt_sink();
    sink.receipt_for_test(receipt);
    sink.finished_for_test(&crate::services::claude_tui::host_input::InputRun::Applied);
}

fn append(path: &std::path::Path, text: &str) {
    use std::io::Write;
    writeln!(
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap(),
        "{text}"
    )
    .unwrap();
}

fn observed(token: &Arc<CancelToken>, path: &std::path::Path) -> Option<Result<NativeUserPin, ()>> {
    use std::io::Write;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap()
        .write_all(b"{\"type\":\"system\",\"subtype\":\"stop_hook_summary\"}\n")
        .unwrap();
    let (sender, _receiver) = std::sync::mpsc::channel();
    let result =
        crate::services::session_backend::read_claude_tui_output_file_until_result_with_harvest(
            &path.display().to_string(),
            0,
            sender,
            Some(token.clone()),
            crate::services::provider::SessionProbe::process(|| true),
        )
        .unwrap();
    assert!(matches!(
        result.0,
        crate::services::provider::ReadOutputResult::Completed { .. }
    ));
    token.native_stop.receipt_sink().observed()
}

#[test]
fn b1_fresh_writer_pins_after_real_boundary_for_existing_and_enoent() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = tempfile::tempdir().unwrap();
    for exists in [true, false] {
        let session = format!("b1-fresh-{exists}");
        let path = dir.path().join(format!("{exists}.jsonl"));
        let past = format!(
            "{}\n{{\"type\":\"system\",\"subtype\":\"turn_duration\"}}\n",
            user("own", "past")
        );
        if exists {
            std::fs::write(&path, &past).unwrap();
        }
        binding(&session, &path);
        let token = Arc::new(CancelToken::new());
        fresh(&session, &path, "own", &token);
        append(&path, &user("own", "first-a"));
        let pin = observed(&token, &path)
            .expect("Applied writer must reach token sink")
            .unwrap();
        assert_eq!(pin.uuid, "first-a");
        assert_eq!(pin.range.0, if exists { past.len() as u64 } else { 0 });
        assert!(!token.cancelled.load(std::sync::atomic::Ordering::Relaxed));
        tui_prompt_dedupe::clear_tmux_runtime_binding(&session);
    }
}

#[test]
fn b3_first_foreign_user_is_irrevocable_even_when_exact_arrives_later() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("foreign.jsonl");
    let session = "b3-foreign";
    binding(session, &path);
    let token = Arc::new(CancelToken::new());
    fresh(session, &path, "own", &token);
    append(
        &path,
        &format!("{}\n{}", user("foreign", "b"), user("own", "a")),
    );
    assert_eq!(
        observed(&token, &path),
        Some(Err(())),
        "first foreign candidate must be rejected, never skipped"
    );
    std::fs::write(&path, format!("{}\n", user("own", "later-a"))).unwrap();
    assert_eq!(
        observed(&token, &path),
        Some(Err(())),
        "rejection is immutable"
    );
    tui_prompt_dedupe::clear_tmux_runtime_binding(session);
}

#[test]
fn b5_crlf_wrapper_is_exact_but_replacement_inode_is_rejected() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = tempfile::tempdir().unwrap();
    for replace in [false, true] {
        let session = format!("b5-exact-{replace}");
        let path = dir.path().join(format!("{replace}.jsonl"));
        let frame = format!("head\r\n{}\r\ntail", "긴 입력 ".repeat(500));
        std::fs::write(
            &path,
            format!(
                "{}\n{{\"type\":\"system\",\"subtype\":\"turn_duration\"}}\n",
                user(&frame, "past")
            ),
        )
        .unwrap();
        binding(&session, &path);
        let token = Arc::new(CancelToken::new());
        fresh(&session, &path, &frame, &token);
        append(
            &path,
            &user(
                &format!(
                    "\n\n<pasted_content id=\"a1b2\">\n{}\n</pasted_content id=\"a1b2\">\n",
                    frame.replace("\r\n", "\n")
                ),
                "exact-a",
            ),
        );
        if replace {
            let replacement = path.with_extension("new");
            std::fs::copy(&path, &replacement).unwrap();
            std::fs::rename(replacement, &path).unwrap();
            assert_eq!(
                observed(&token, &path),
                Some(Err(())),
                "other inode is never receipt proof"
            );
        } else {
            assert_eq!(
                observed(&token, &path)
                    .expect("exact frame receipt")
                    .unwrap()
                    .uuid,
                "exact-a"
            );
        }
        tui_prompt_dedupe::clear_tmux_runtime_binding(&session);
    }
}

#[test]
fn b6_reader_observes_native_user_appended_after_applied_and_seal() {
    use std::io::Write;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("late-native.jsonl");
    std::fs::write(&path, "").unwrap();
    let session = "b6-reader-late";
    binding(session, &path);
    let token = Arc::new(CancelToken::new());
    fresh(session, &path, "own", &token);
    assert_eq!(
        token.native_stop.receipt_sink().observed(),
        None,
        "seal is not a UUID"
    );
    let (sender, _receiver) = std::sync::mpsc::channel();
    let (reader_token, reader_path) = (token.clone(), path.clone());
    let appended = std::sync::Once::new();
    let reader = std::thread::spawn(move || {
        crate::services::session_backend::read_claude_tui_output_file_until_result_with_harvest(
            &reader_path.display().to_string(),
            0,
            sender,
            Some(reader_token),
            crate::services::provider::SessionProbe::process(move || {
                // Append after the reader observes empty EOF, without a scheduler timeout.
                appended.call_once(|| {
                    let mut file = std::fs::OpenOptions::new()
                        .append(true)
                        .open(&reader_path)
                        .unwrap();
                    writeln!(file, "{}", user("own", "late-a")).unwrap();
                    writeln!(
                        file,
                        "{{\"type\":\"system\",\"subtype\":\"stop_hook_summary\"}}"
                    )
                    .unwrap();
                });
                true
            }),
        )
        .unwrap()
    });
    assert!(matches!(
        reader.join().unwrap().0,
        crate::services::provider::ReadOutputResult::Completed { .. }
    ));
    assert_eq!(
        token
            .native_stop
            .receipt_sink()
            .observed()
            .unwrap()
            .unwrap()
            .uuid,
        "late-a"
    );
    tui_prompt_dedupe::clear_tmux_runtime_binding(session);
}

#[test]
fn b7_sid_spawn_partial_and_missing_uuid_never_borrow_a_later_user() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = tempfile::tempdir().unwrap();
    for case in ["sid", "spawn", "uuid", "fuzzy", "partial"] {
        let session = format!("b7-{case}");
        let path = dir.path().join(format!("{case}.jsonl"));
        std::fs::write(&path, "").unwrap();
        binding(&session, &path);
        let mut first: serde_json::Value = serde_json::from_str(&user("own", "a")).unwrap();
        match case {
            "sid" => first["sessionId"] = json!("foreign-sid"),
            "uuid" => {
                first.as_object_mut().unwrap().remove("uuid");
            }
            "fuzzy" => first["message"]["content"] = json!("prefix own suffix"),
            _ => {}
        }
        let token = Arc::new(CancelToken::new());
        fresh(&session, &path, "own", &token);
        if case != "partial" {
            append(&path, &first.to_string());
        }
        if case == "spawn" {
            let marker = session_host::session_temp_path(&session, "spawn_nonce");
            std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
            std::fs::write(marker, "new-spawn").unwrap();
        }
        if case == "partial" {
            use std::io::Write;
            std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(b"{\"type\":\"user\"")
                .unwrap();
            assert_eq!(
                token.native_stop.observe_native_input(),
                None,
                "partial line is not a user proof"
            );
        } else {
            assert_eq!(observed(&token, &path), Some(Err(())), "{case}");
            use std::io::Write;
            writeln!(
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .unwrap(),
                "{}",
                user("own", "later")
            )
            .unwrap();
            assert_eq!(
                observed(&token, &path),
                Some(Err(())),
                "{case} rejection cannot change"
            );
        }
        assert_eq!(
            CancelToken::new().native_stop.receipt_sink().observed(),
            None,
            "restore/direct token stays without writer proof"
        );
        tui_prompt_dedupe::clear_tmux_runtime_binding(&session);
    }
}

#[test]
fn p2_new_pane_rearms_a_rejected_token_but_same_pane_cannot() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rearm.jsonl");
    let session = "p2-rearm";
    std::fs::write(&path, "").unwrap();
    binding(session, &path);
    let token = Arc::new(CancelToken::new());
    fresh(session, &path, "own", &token);
    append(&path, &user("foreign", "first-foreign"));
    assert_eq!(observed(&token, &path), Some(Err(())));
    std::io::Write::write_all(
        &mut std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap(),
        b"{\"type\":\"system\",\"subtype\":\"turn_duration\"}\n",
    )
    .unwrap();
    // Another Applied attempt on the same pane must not erase the first foreign user.
    fresh(session, &path, "own", &token);
    append(&path, &user("own", "same-pane-a"));
    assert_eq!(
        observed(&token, &path),
        Some(Err(())),
        "same incarnation remains immutable"
    );
    std::io::Write::write_all(
        &mut std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap(),
        b"{\"type\":\"system\",\"subtype\":\"turn_duration\"}\n",
    )
    .unwrap();
    let incarnation =
        crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation::prepare_at(
            "claude",
            session,
            None,
            Some("receipt-sid"),
            false,
            Some(dir.path().to_path_buf()),
        )
        .unwrap();
    std::fs::write(
        session_host::session_temp_path(session, "spawn_nonce"),
        &incarnation.context.execution_nonce,
    )
    .unwrap();
    fresh(session, &path, "own", &token);
    append(&path, &user("own", "new-pane-a"));
    assert!(
        observed(&token, &path).unwrap().is_ok(),
        "new pane must rearm after rejection"
    );
    tui_prompt_dedupe::clear_tmux_runtime_binding(session);
}

#[test]
fn p2_missing_binding_or_unreadable_marker_stays_pending_until_retry() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transient.jsonl");
    let session = "p2-transient";
    std::fs::write(&path, "").unwrap();
    binding(session, &path);
    let token = Arc::new(CancelToken::new());
    fresh(session, &path, "own", &token);
    append(&path, &user("own", "a"));
    tui_prompt_dedupe::clear_tmux_runtime_binding(session);
    assert_eq!(
        observed(&token, &path),
        None,
        "temporarily missing binding is pending"
    );
    binding(session, &path);
    let marker = session_host::session_temp_path(session, "spawn_nonce");
    std::fs::create_dir(&marker).unwrap();
    assert_eq!(
        observed(&token, &path),
        None,
        "unreadable marker is pending"
    );
    std::fs::remove_dir(marker).unwrap();
    assert!(observed(&token, &path).unwrap().is_ok());
    tui_prompt_dedupe::clear_tmux_runtime_binding(session);
}

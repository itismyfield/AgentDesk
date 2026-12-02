use super::*;

fn composer(fake: &Fake, draft: &str, queued: bool, images: usize) {
    let state = serde_json::json!({"text": draft, "cursor": draft.chars().count(),
        "queued": queued, "images": images, "accepted": []});
    fs::write(fake.dir.path().join("composer.json"), state.to_string()).unwrap();
    let base = fake.dir.path().join("tmux-base");
    fs::rename(fake.dir.path().join("tmux"), &base).unwrap();
    let program = format!(
        r#"#!/bin/sh
d='{}'
"$d/tmux-base" "$@" || exit $?
python3 - "$d" "$2" "$@" <<'PY'
import json, pathlib, sys
d = pathlib.Path(sys.argv[1])
p = d / 'composer.json'
s = json.loads(p.read_text())
if sys.argv[2] == 'paste-buffer':
    text = (d / 'buffer').read_text()
    at = s['cursor']
    if s.get('selection'):
        at, end = s['selection']
        s['text'] = s['text'][:at] + s['text'][end:]
        s['selection'] = None
    s['text'] = s['text'][:at] + text + s['text'][at:]
    s['cursor'] = at + len(text)
elif sys.argv[2] == 'send-keys' and sys.argv[-1].endswith('Enter'):
    s['accepted'].append({{'text': s['text'], 'images': s['images'], 'queued': s['queued']}})
    s['text'] = ''
    s['cursor'] = 0
    s['images'] = 0
p.write_text(json.dumps(s))
PY
"#,
        fake.dir.path().display()
    );
    let path = fake.dir.path().join("tmux");
    fs::write(&path, program).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn accepted(fake: &Fake) -> Vec<serde_json::Value> {
    let state: serde_json::Value =
        serde_json::from_slice(&fs::read(fake.dir.path().join("composer.json")).unwrap()).unwrap();
    state["accepted"].as_array().unwrap().clone()
}

#[test]
fn unproven_draft_preserves_text_and_images_for_the_existing_queue() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    for images in [0, 1] {
        let fake = Fake::new();
        let draft = "쓰다 만 초안\n두 번째 줄 ";
        let shown = format!(
            "\n› {}\n\n  90% context left\n",
            draft.replace('\n', "\n  ")
        );
        let shown = if images > 0 {
            with_image(&shown)
        } else {
            shown
        };
        fake.answers("cap", &[&shown]);
        composer(&fake, draft, false, images);
        assert_eq!(
            fake.run(&FakeLedger::default()),
            Outcome::NotSent(Veto::DraftNavigationUnproven)
        );
        assert!(accepted(&fake).is_empty());
        let state: serde_json::Value =
            serde_json::from_slice(&fs::read(fake.dir.path().join("composer.json")).unwrap())
                .unwrap();
        assert_eq!(state["text"], draft);
        assert_eq!(state["images"], images);
        assert_eq!((fake.calls("paste-buffer"), fake.enters()), (0, 0));
    }
}

#[test]
fn completion_or_pane_replacement_during_preparation_cannot_open_a_new_turn() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    for replaced in [false, true] {
        let fake = Fake::new();
        if replaced {
            fake.flag("replace_pane");
        } else {
            fs::write(
                fake.dir.path().join("on_load"),
                ended("task_complete", Some(T)),
            )
            .unwrap();
        }
        let ledger = FakeLedger::default();
        let expected = if replaced {
            Veto::PaneUnavailable
        } else {
            Veto::NotBusy
        };
        assert_eq!(fake.run(&ledger), Outcome::NotSent(expected));
        assert_eq!((fake.calls("paste-buffer"), fake.enters()), (0, 0));
        assert_eq!(ledger.withdrawn.get(), 1);
    }
}

fn preparation_composer_change(case: &str) {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let fake = Fake::new();
    fake.caps(&["busy_empty.ansi"]);
    composer(&fake, "", false, 0);
    let mut changed =
        serde_json::json!({"text":"", "cursor":0,"queued":false,"images":0,"accepted":[]});
    let (capture, veto) = match case {
        "text" => {
            changed["text"] = "사람이 준비 중 쓴 초안".into();
            (
                "\n› 사람이 준비 중 쓴 초안\n\n  90% context left\n".to_string(),
                Veto::DraftNavigationUnproven,
            )
        }
        "spaces" => {
            changed["text"] = "  ".into();
            (
                "\n›   \n\n  90% context left\n".to_string(),
                Veto::DraftNavigationUnproven,
            )
        }
        "selected" => {
            changed["text"] = "선택한 초안".into();
            changed["selection"] = serde_json::json!([0, 6]);
            (
                "\n› \x1b[7m선택한 초안\x1b[0m\n\n  90% context left\n".to_string(),
                Veto::DraftSelectionUnproven,
            )
        }
        "command" => {
            changed["text"] = "/compact\n메모".into();
            (
                "\n› /compact\n  메모\n\n  90% context left\n".to_string(),
                Veto::DraftCommandUnproven,
            )
        }
        "image" => {
            changed["images"] = 1.into();
            (
                with_image(&fixture("busy_empty.ansi")),
                Veto::DraftImagePositionUnproven,
            )
        }
        "modal" => (fixture("overlay.ansi"), Veto::Modal),
        "resize" => {
            fs::write(fake.dir.path().join("meta.after.json"), r#"{"width":81}"#).unwrap();
            (fixture("busy_empty.ansi"), Veto::ComposerUnread)
        }
        _ => unreachable!(),
    };
    fs::write(fake.dir.path().join("cap.after"), &capture).unwrap();
    fs::write(
        fake.dir.path().join("composer.after.json"),
        changed.to_string(),
    )
    .unwrap();
    let ledger = FakeLedger::default();
    assert_eq!(fake.run(&ledger), Outcome::NotSent(veto), "{case}");
    assert_eq!(
        (fake.calls("paste-buffer"), fake.enters()),
        (0, 0),
        "{case}"
    );
    assert_eq!(
        (ledger.registered.get(), ledger.withdrawn.get()),
        (1, 1),
        "{case}"
    );
    assert_eq!(fake.calls("delete-buffer"), 1);
    let preserved: serde_json::Value =
        serde_json::from_slice(&fs::read(fake.dir.path().join("composer.json")).unwrap()).unwrap();
    assert_eq!(preserved, changed, "{case}");
    assert!(
        crate::services::tui_input::human_frame::history::append::projection(
            "codex",
            &fake.session(),
            NONCE
        )
        .is_none(),
        "reserved entry must be withdrawn"
    );
}

#[test]
fn final_composer_rechecks_text_changed_during_preparation() {
    preparation_composer_change("text");
}

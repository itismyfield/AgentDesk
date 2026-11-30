use super::super::BusyObservation;
use super::*;
use crate::services::tui_prompt_dedupe::binding_events::SourceId;
use std::cell::Cell;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

#[test]
fn all_held_reasons_keep_their_log_names() {
    use HeldReason::*;
    for (reason, name) in [
        (HostUnavailable, "host_unavailable"),
        (ExecutionDead, "execution_dead"),
        (OutputNotReady, "output_not_ready"),
        (CaptureUnreadable, "capture_unreadable"),
        (Modal, "modal"),
        (SourceAuthorityBusy, "source_authority_busy"),
        (SourceMissing, "source_missing"),
        (SourceChanged, "source_changed"),
        (JsonlUnknown, "jsonl_unknown"),
    ] {
        assert_eq!(reason.as_str(), name);
    }
    let held = BusyObservation::only(BusyState::Held);
    assert_eq!(held.held_reason(), Some("host_unavailable"));
}

#[test]
fn held_reason_is_selected_by_the_first_failed_live_observation() {
    let fail = |alive, output, screen: Option<&str>| {
        observe(
            || alive,
            || false,
            || output,
            || screen.map(str::to_owned),
            || panic!("a failed pane observation must not read the source"),
        )
        .held_reason
    };
    assert_eq!(fail(false, false, None), Some(HeldReason::ExecutionDead));
    assert_eq!(fail(true, false, None), Some(HeldReason::OutputNotReady));
    assert_eq!(fail(true, true, None), Some(HeldReason::CaptureUnreadable));
    assert_eq!(
        fail(true, true, Some("Run this tool? allow / deny\n❯ ")),
        Some(HeldReason::Modal)
    );
    assert_eq!(
        observe(
            || true,
            || true,
            || panic!("already idle"),
            || None,
            || unreachable!()
        )
        .state,
        BusyState::Idle
    );
}

fn pinned(path: &Path) -> Source {
    let meta = std::fs::metadata(path).unwrap();
    Source {
        id: SourceId {
            session_id: "replayed-source".into(),
            path: path.into(),
            dev: meta.dev(),
            ino: meta.ino(),
        },
        offset: meta.len(),
    }
}

#[test]
fn replay_keeps_source_identity_and_uses_the_existing_jsonl_reader() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let quiet = b"{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"stop_reason\":\"end_turn\",\"content\":[{\"type\":\"text\",\"text\":\"done\"}]}}\n{\"type\":\"system\",\"subtype\":\"turn_duration\"}\n";
    let busy = b"{\"type\":\"user\",\"uuid\":\"u1\",\"message\":{\"role\":\"user\",\"content\":\"working\"}}\n";
    let torn = b"{\"type\":\"us";
    for (bytes, expected) in [
        (quiet.as_slice(), (BusyState::Idle, None)),
        (busy.as_slice(), (BusyState::Busy, None)),
        (
            torn.as_slice(),
            (BusyState::Held, Some(HeldReason::JsonlUnknown)),
        ),
    ] {
        std::fs::write(file.path(), bytes).unwrap();
        let source = pinned(file.path());
        let reads = Cell::new(0);
        let read = observe_source(|| {
            reads.set(reads.get() + 1);
            Some(source.clone())
        });
        assert_eq!((read.state, read.held_reason), expected);
        assert_eq!(
            reads.get(),
            2,
            "initial pin and the existing final source check"
        );
        assert_eq!(read.source.unwrap().id, source.id);
        assert_eq!(std::fs::read(file.path()).unwrap(), bytes);
    }
}

#[test]
fn replay_distinguishes_a_missing_binding_from_a_changed_source() {
    let idle = "❯ ";
    let missing = observe(
        || true,
        || false,
        || true,
        || Some(idle.to_owned()),
        || observe_source(|| None),
    );
    assert_eq!(
        (missing.state, missing.held_reason),
        (BusyState::Held, Some(HeldReason::SourceMissing))
    );
    let original = tempfile::NamedTempFile::new().unwrap();
    let replacement = tempfile::NamedTempFile::new().unwrap();
    let mut reads = [pinned(original.path()), pinned(replacement.path())].into_iter();
    let changed = observe_source(|| reads.next());
    assert_eq!(changed.held_reason, Some(HeldReason::SourceChanged));
    assert!(changed.source.is_none());
}

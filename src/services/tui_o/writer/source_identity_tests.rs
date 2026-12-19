//! A Claude hook may fill the empty session of a stored source on a renumbered dev: O reads it as
//! that source, keeps sources already stored apart, and halts on changed earlier bytes.

use std::io::{Seek, SeekFrom};

use super::*;
use crate::services::tui_o::shadow::capture::renumber;
use crate::services::tui_o::store::rotation::{Boundary, SourceLink};
use crate::services::tui_o::store::spool::source_key;
use crate::services::tui_o::writer::boot;
use crate::services::tui_o::writer::rotation::Sources;

const REBOOT: u64 = 1 << 40;
const SECOND_REBOOT: u64 = 1 << 41;

#[path = "park_alias_tests.rs"]
mod park_alias;

/// A switched-over channel whose startup bound `t.jsonl` with an empty session.
fn started_empty(body: &[u8]) -> (Harness, PathBuf, SourceId, Arc<FakeBindings>) {
    let mut stored = None;
    let harness = Harness::build(|runtime| {
        let path = runtime.join("t.jsonl");
        std::fs::write(&path, body).unwrap();
        let source_id = source_id_for("", &path).unwrap();
        stored = Some((path, source_id.clone()));
        let (delivery_start, prefix_hash) = (body.len() as u64, hex::encode(Sha256::digest(body)));
        vec![InitSource {
            source_id,
            delivery_start,
            prefix_hash,
        }]
    });
    let (path, source) = stored.unwrap();
    let bindings = Arc::new(FakeBindings::new());
    let target = BindingTarget::Source(source.clone());
    bindings.commit(bound(1, None, target, BindingCause::Startup, None));
    harness.gate.acquired();
    (harness, path, source, bindings)
}

/// `source`'s file as a stat names it now, under `session`.
fn named(source: &SourceId, session: &str) -> SourceId {
    source_id_for(session, &source.path).unwrap()
}

fn resume(seq: u64, old: &SourceId, new: &SourceId) -> BindingEvent {
    let target = BindingTarget::Source(new.clone());
    bound(seq, Some(old), target, BindingCause::Resume, None)
}

/// Every stored cursor on `source`'s path and inode, whatever its session or dev.
fn copies(harness: &Harness, source: &SourceId) -> usize {
    let cursors = harness.channel().cursors().cloned().collect::<Vec<_>>();
    let same = cursors
        .iter()
        .filter(|c| c.source.path == source.path && c.source.ino == source.ino);
    same.count()
}

fn halted_with(alarms: &[WriterAlarm], wanted: &str) -> bool {
    matches!(alarms.last(), Some(WriterAlarm::Halted { detail }) if detail.contains(wanted))
}

/// Stores `d` beside `w` as a writer before this change applied seq 2's resume: link, cursor,
/// then checkpoint. `ahead` also spools `d` past `w`'s cursor and names `w` its parent.
fn stored_apart(harness: &Harness, w: &SourceId, d: &SourceId, ahead: bool) -> SourceLink {
    let mut store = harness.channel();
    let link = SourceLink {
        source: d.clone(),
        seq: 2,
        parent: ahead.then(|| w.clone()),
        hot_candidate: None,
        committed_at: Utc::now(),
        boundary: Boundary::Pending {
            candidates: vec![0],
        },
    };
    let mut rotation = store.rotation().unwrap();
    rotation.links.insert(source_key(d), link.clone());
    store.write_rotation(&rotation).unwrap();
    let attached = store.attach_source(d).unwrap();
    if ahead {
        append(&w.path, &row("m2", "second"));
        let mut capture = SourceCapture::reopen(d.clone(), 0, &attached.prefix_hash).unwrap();
        let CaptureOutcome::Batch(batch) = capture.poll(MAX_READ_BYTES) else {
            panic!("capture failed");
        };
        store.append_spool(&batch, &capture.prefix_hash()).unwrap();
        assert!(
            store.cursor(d).unwrap().captured_through > store.cursor(w).unwrap().captured_through
        );
    }
    store.set_binding_checkpoint(2).unwrap();
    link
}

#[tokio::test(start_paused = true)]
async fn a_rekey_and_replacement_in_one_batch_preserve_proof_and_retire_the_reader() {
    use crate::services::tui_o::writer::pieces::UnitDeriver;
    use crate::services::tui_o::writer::rotation::RETIRE_QUIET;
    use crate::services::tui_o::writer::test_support::transition::hop_at;
    use std::collections::VecDeque;

    let (harness, path, old, bindings) = started(b"");
    let (_, successor) = transcript(&path, "next.jsonl", "next", &row("m1", "new output"));
    let mut writer = harness.writer();
    let mut sources = Sources::new(CHANNEL, ShadowProvider::Claude, bindings.clone());
    let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
    let mut owed = VecDeque::new();
    sources
        .resume(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    sources.follow(&mut writer).unwrap();
    assert_eq!(writer.store().binding_checkpoint().unwrap(), Some(1));

    let _reboot = renumber::shift(&path, REBOOT);
    let refreshed = named(&old, &old.session_id);
    assert_ne!(old.dev, refreshed.dev);
    bindings.commit(hop_at(
        2,
        "tmux",
        Some(&old),
        &refreshed,
        BindingCause::SameSessionVerified,
        "user_prompt_submit",
    ));
    let mut replacement = hop_at(
        3,
        "tmux",
        Some(&refreshed),
        &successor,
        BindingCause::Clear,
        "session_start",
    );
    replacement.execution_nonce = "replacement".into();
    bindings.commit(replacement);
    sources.follow(&mut writer).unwrap();
    let (rotation, checkpoint, atomic) = writer.store().binding_snapshot().unwrap();
    assert_eq!((checkpoint, atomic), (Some(3), true));
    assert!(writer.store().cursor(&old).is_none());
    let hop = &rotation.successors[&source_key(&refreshed)];
    assert_eq!(
        (&hop.source, hop.proof, hop.replaced_by),
        (&successor, Some(3), Some(3))
    );

    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    sources.tend(&mut writer).unwrap();
    assert!(!writer.store().cursor(&refreshed).unwrap().retired);
    tokio::time::advance(RETIRE_QUIET).await;
    sources.tend(&mut writer).unwrap();
    assert!(writer.store().cursor(&refreshed).unwrap().retired);
    assert!(!writer.store().cursor(&successor).unwrap().retired);
}

#[tokio::test(start_paused = true)]
async fn a_filled_return_to_an_empty_session_source_survives_restarts_without_reviving_its_old_hop()
{
    let (harness, path, w, bindings) = started_empty(&row("m0", "before the switch"));
    let (x_path, x) = transcript(&path, "x.jsonl", "x", b"");
    let target = BindingTarget::Source(x.clone());
    bindings.commit(bound(2, Some(&w), target, BindingCause::Clear, None));
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    append(&x_path, &row("x1", "x one"));
    polls(3).await;
    halt(stop, task).await;
    let _reboot = renumber::shift(&path, REBOOT);
    bindings.commit(resume(3, &x, &named(&w, "A")));
    for round in 0..3 {
        boot::capture();
        let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
        polls(3).await;
        assert!(!task.is_finished(), "round {round}");
        let rotation = harness.channel().rotation().unwrap();
        assert!(
            !rotation.successors.contains_key(&source_key(&w)),
            "round {round}"
        );
        let back = rotation
            .successors
            .get(&source_key(&x))
            .map(|next| &next.source);
        assert_eq!(back, Some(&w), "round {round}");
        let channel = harness.channel();
        assert_eq!(channel.cursors().count(), 2, "round {round}");
        assert!(
            channel.cursor(&w).is_some() && channel.cursor(&x).is_some(),
            "round {round}"
        );
        let reported: Vec<_> = boot::events()
            .into_iter()
            .filter(|event| {
                event.channel == CHANNEL && event.stage == "resume_replay" && event.status == "ok"
            })
            .map(|event| event.details.resume_replay.unwrap().sources)
            .collect();
        assert_eq!(reported, [2], "round {round}");
        let pending = |link: &SourceLink| matches!(link.boundary, Boundary::Pending { .. });
        assert!(!rotation.links.values().any(pending), "round {round}");
        let alarms = harness.alarms.taken();
        assert!(!alarms.iter().any(|a| matches!(
            a,
            WriterAlarm::Halted { .. } | WriterAlarm::HaltedMissingSource { .. }
        )));
        assert_eq!(harness.channel().binding_checkpoint().unwrap(), Some(3));
        halt(stop, task).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_filled_rebind_onto_a_stored_source_whose_bytes_changed_halts_without_attaching() {
    let body = row("m0", &"x".repeat(6000));
    for case in ["rewritten", "other inode"] {
        let (harness, path, w, bindings) = started_empty(&body);
        let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
        append(&path, &row("m1", "first"));
        polls(3).await;
        let mut filled = named(&w, "A");
        if case == "rewritten" {
            // Far behind the tail a poll re-reads, so only the bind's own check sees it.
            let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            file.seek(SeekFrom::Start(40)).unwrap();
            file.write_all(b"y").unwrap();
        } else {
            filled.ino += 1;
        }
        bindings.commit(resume(2, &w, &filled));
        polls(3).await;
        assert!(task.is_finished(), "{case}");
        let wanted = match case {
            "rewritten" => "source bytes before the cursor changed",
            _ => "bound source: source replaced",
        };
        let alarms = harness.alarms.taken();
        assert!(halted_with(&alarms, wanted), "{case}: {alarms:?}");
        assert_eq!(copies(&harness, &w), 1, "{case}");
        if case == "rewritten" {
            let rotation = harness.channel().rotation().unwrap();
            assert_eq!(alarms.len(), 1);
            assert!(rotation.links.is_empty() && rotation.successors.is_empty());
        }
        assert_eq!(harness.channel().binding_checkpoint().unwrap(), Some(1));
        assert_eq!(harness.port.posts(), ["first"], "{case}");
        drop(stop);
    }
}

#[tokio::test(start_paused = true)]
async fn a_first_start_names_its_missing_baseline_alias_as_missing() {
    let (harness, path, w, bindings) = started_empty(&row("m0", "before the loss"));
    bindings.commit(resume(2, &w, &named(&w, "A")));
    std::fs::remove_file(&path).unwrap();
    let (_stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    polls(3).await;
    assert!(task.is_finished());
    let alarms = harness.alarms.taken();
    assert!(
        matches!(alarms.last(), Some(WriterAlarm::HaltedMissingSource { source, .. }) if *source == w),
        "{alarms:?}"
    );
    assert_eq!(harness.channel().binding_checkpoint().unwrap(), None);
}

#[tokio::test(start_paused = true)]
async fn device_change_resume_preserves_delivery_and_legacy_pending_across_restarts() {
    for legacy in [false, true] {
        let pair = std::env::var_os("ADK_OBS_DEVICE_PAIR").map(PathBuf::from);
        let backing = pair.as_ref().map(|root| {
            let before = tempfile::tempdir_in(root.join("before")).unwrap();
            let after = tempfile::tempdir_in(root.join("after")).unwrap();
            for dir in [&before, &after] {
                std::fs::write(dir.path().join("t.jsonl"), b"").unwrap();
            }
            (before, after)
        });
        let body = row("m0", "already delivered");
        let mut original = None;
        let harness = Harness::build(|root| {
            let path = root.join("t.jsonl");
            if let Some((before, _)) = &backing {
                std::os::unix::fs::symlink(before.path().join("t.jsonl"), &path).unwrap();
            }
            std::fs::write(&path, &body).unwrap();
            let source_id = source_id_for("", &path).unwrap();
            original = Some(source_id.clone());
            vec![InitSource {
                source_id,
                delivery_start: body.len() as u64,
                prefix_hash: hex::encode(Sha256::digest(&body)),
            }]
        });
        let old = original.unwrap();
        let bindings = Arc::new(FakeBindings::new());
        bindings.commit(bound(
            1,
            None,
            BindingTarget::Source(old.clone()),
            BindingCause::Startup,
            None,
        ));
        harness.gate.acquired();
        let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
        append(&old.path, &row("m1", "before device change"));
        polls(3).await;
        halt(stop, task).await;
        let _simulated = if let Some((before, after)) = &backing {
            let next = after.path().join("t.jsonl");
            std::fs::copy(before.path().join("t.jsonl"), &next).unwrap();
            std::fs::remove_file(&old.path).unwrap();
            std::os::unix::fs::symlink(next, &old.path).unwrap();
            None
        } else {
            Some(renumber::shift(&old.path, REBOOT))
        };
        let new = named(&old, "filled-session");
        assert_ne!(old.dev, new.dev);
        assert_eq!(old.ino, new.ino, "device renumbering preserves inode");
        assert_eq!(old.path, new.path);
        if pair.is_some() {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(std::fs::metadata(&old.path).unwrap().dev(), new.dev);
            println!(
                "REAL_DEVICE_CHANGE legacy={legacy} old_dev={} new_dev={} ino={}",
                old.dev, new.dev, new.ino
            );
        }
        bindings.commit(resume(2, &old, &new));
        if legacy {
            stored_apart(&harness, &old, &new, false);
        }
        for restart in 0..3 {
            let (stop, task) =
                spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
            if restart == 0 {
                append(&old.path, &row("m2", "after device change"));
            }
            polls(3).await;
            assert!(!task.is_finished(), "legacy={legacy} restart={restart}");
            assert_eq!(
                harness.port.posts(),
                ["before device change", "after device change"]
            );
            let store = harness.channel();
            assert_eq!(store.cursors().count(), if legacy { 2 } else { 1 });
            let pending = store
                .rotation()
                .unwrap()
                .links
                .values()
                .filter(|link| matches!(link.boundary, Boundary::Pending { .. }))
                .count();
            assert_eq!(pending, usize::from(legacy));
            let alarms = harness.alarms.taken();
            assert!(!alarms.iter().any(|alarm| matches!(
                alarm,
                WriterAlarm::Halted { .. } | WriterAlarm::HaltedMissingSource { .. }
            )));
            assert_eq!(
                alarms
                    .iter()
                    .filter(|alarm| matches!(alarm, WriterAlarm::BoundaryPending { .. }))
                    .count(),
                usize::from(legacy)
            );
            halt(stop, task).await;
        }
    }
}

// A cursor the resume preflight continues is the one the writer reads on: after an exact name, a
// renumbered dev or an empty session's filled rebind, only what follows the resume is posted.
#[tokio::test(start_paused = true)]
async fn a_cursor_the_resume_preflight_continues_is_read_on_without_reposting() {
    for variant in ["exact", "renumbered", "empty"] {
        let body = row("m0", "before the switch");
        let (harness, path, stored, bindings) = match variant {
            "empty" => started_empty(&body),
            _ => started(&body),
        };
        let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
        append(&path, &row("m1", "first"));
        polls(3).await;
        halt(stop, task).await;
        let _reboot = (variant == "renumbered").then(|| renumber::shift(&path, REBOOT));
        let session = if variant == "empty" { "A" } else { "s1" };
        let resumed = named(&stored, session);
        let cursors = harness.channel().cursors().cloned().collect::<Vec<_>>();
        let offset = crate::services::tui_o::writer::claude_resume_offset(&cursors, &resumed);
        assert_eq!(
            offset,
            Ok(Some(std::fs::metadata(&path).unwrap().len())),
            "{variant}"
        );
        bindings.commit(resume(2, &stored, &resumed));
        let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
        append(&path, &row("m2", "after the resume"));
        polls(3).await;
        assert!(!task.is_finished(), "{variant}");
        assert_eq!(
            harness.port.posts(),
            ["first", "after the resume"],
            "{variant}"
        );
        assert_eq!(harness.alarms.taken(), [], "{variant}");
        halt(stop, task).await;
    }
}

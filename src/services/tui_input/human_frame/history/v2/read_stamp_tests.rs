use super::super::channel_views::{IndexCounts, Views};
use super::super::native::{Disposition, barrier::Barrier};
use super::super::native_support::Fixture;
use super::*;
use std::cell::{Cell, RefCell};
use std::io::Write;

const NS: &str = "native-fixture";
const FRAME: &str = "한국어 원본 입력";

thread_local! {
    static WORK: RefCell<Option<HistoryWork>> = const { RefCell::new(None) };
}

pub(in super::super) fn observe_work(record: impl FnOnce(&mut HistoryWork)) {
    WORK.with(|slot| {
        if let Some(work) = slot.borrow_mut().as_mut() {
            record(work);
        }
    });
}

fn measure_work<T>(writer: Option<u64>, run: impl FnOnce() -> T) -> (T, HistoryWork) {
    struct Restore(Option<HistoryWork>);

    impl Drop for Restore {
        fn drop(&mut self) {
            WORK.with(|slot| slot.replace(self.0.take()));
        }
    }

    let work = HistoryWork {
        index: writer.map(|writer| IndexCounts {
            writer,
            ..Default::default()
        }),
        ..Default::default()
    };
    let _restore = Restore(WORK.with(|slot| slot.replace(Some(work))));
    let result = run();
    (result, WORK.with(|slot| slot.take()).unwrap())
}

fn scratch() -> (crate::config::TestRuntimeRootGuard, tempfile::TempDir) {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let root = runtime.path().join("runtime");
    std::fs::create_dir_all(&root).unwrap();
    let dir = tempfile::tempdir_in(root).unwrap();
    (runtime, dir)
}

fn later() -> SystemTime {
    SystemTime::now() + Duration::from_secs(10)
}

fn stat(path: &Path) -> Fingerprint {
    Fingerprint::of(&std::fs::metadata(path).unwrap()).unwrap()
}

/// Returns once a write gets a later change time than `path` has, whatever the clock tick.
fn tick_past(path: &Path) {
    let (probe, deadline) = (path.with_extension("tick"), SystemTime::now() + SETTLED);
    while {
        std::fs::write(&probe, "").unwrap();
        stat(&probe).change <= stat(path).change
    } {
        assert!(SystemTime::now() < deadline, "ctime never advanced");
    }
}

/// Rewrites the same inode with `new` and restores its mtime, leaving only length and ctime.
fn rewritten(path: &Path, new: &str) {
    let old = stat(path);
    let mut file = std::fs::File::options()
        .write(true)
        .truncate(true)
        .open(path)
        .unwrap();
    file.write_all(new.as_bytes()).unwrap();
    file.set_modified(old.modified).unwrap();
    let now = stat(path);
    assert_eq!((now.ino, now.modified), (old.ino, old.modified));
    assert_eq!(now.len == old.len, new.len() as u64 == old.len);
    assert_ne!(now.change, old.change);
}

fn swapped(path: &Path, new: &str) {
    let old = stat(path);
    let next = path.with_extension("next");
    std::fs::write(&next, new).unwrap();
    let file = std::fs::File::options().write(true).open(&next).unwrap();
    file.set_modified(old.modified).unwrap();
    std::fs::rename(&next, path).unwrap();
    let now = stat(path);
    assert_eq!((now.len, now.modified), (new.len() as u64, old.modified));
    assert_ne!(now.ino, old.ino);
}

/// Receipts the fixture's own row, keys it and stores a barrier behind that row.
fn bar(f: &Fixture) -> Barrier {
    let transcript = &f.ticket.source.as_ref().unwrap().transcript;
    let receipt = (transcript.as_path(), 0, "user", Some("own"), FRAME);
    assert_eq!(f.history.receipt(NS, &f.ticket.key, receipt), Some(true));
    f.history.note_native_any_key(NS, &f.ticket).unwrap();
    let mut seen = f.history.native_classification_registrations().unwrap();
    seen.retain(|r| r.ticket.channel_id == f.ticket.channel_id);
    let barrier: Barrier = serde_json::from_value(json!({"namespace":NS,"ticket":f.ticket,
        "membership_range":[0,4],"membership_row":"own","foreign_range":[4,8],"foreign_row":"stop",
        "foreign_hashes":["foreign"],"through":8,
        "registrations_fingerprint":native::registrations_fingerprint(&seen).unwrap()}))
    .unwrap();
    assert!(f.history.record_native_barrier(&barrier).unwrap());
    barrier
}

#[test]
fn history_is_read_until_it_settles_and_then_not_again() {
    let (_runtime, dir) = scratch();
    let path = dir.path().join("frames.json");
    Fixture::at(path.clone(), 83850002, true);
    let written = std::fs::metadata(&path).unwrap().modified().unwrap();
    let mut cache = Cache::default();
    for _ in 0..3 {
        cache.refresh(&path, written, fstat).unwrap();
    }
    assert_eq!(cache.reads, 3, "a write this fresh could repeat its stamp");
    cache.refresh(&path, later(), fstat).unwrap();
    for _ in 0..100 {
        cache.refresh(&path, written, fstat).unwrap();
        assert_eq!(cache.evidence(true, None).unwrap().len(), 1);
        assert_eq!(cache.evidence(false, None).unwrap().len(), 1);
        assert!(cache.state().is_some());
    }
    assert_eq!((cache.reads, cache.derived), (4, 2));
}

#[test]
fn a_change_during_the_read_is_not_kept_under_the_new_stamp() {
    type Change = fn(&Path, &str);
    let cases: [(&str, Change); 2] = [
        ("renamed over", swapped),
        ("rewritten in place, mtime restored", |path, new| {
            tick_past(path);
            rewritten(path, new)
        }),
    ];
    let (_runtime, dir) = scratch();
    for (at, (case, change)) in cases.into_iter().enumerate() {
        let path = dir.path().join(format!("{at}.json"));
        let fixture = Fixture::at(path.clone(), 83850030 + at as u64, true);
        let raw = fixture.history.json().unwrap().to_string();
        std::fs::write(&path, &raw).unwrap();
        let new = raw.replace(NS, "native-fixturX");
        assert_eq!(new.len(), raw.len());
        let (mut cache, mut stamps) = (Cache::default(), 0);
        let changing = |file: &std::fs::File| {
            stamps += 1;
            if stamps == 2 {
                change(&path, &new);
            }
            fstat(file)
        };
        cache.refresh(&path, later(), changing).unwrap();
        let digest = |raw: &str| Some(blake3::hash(raw.as_bytes()));
        assert_eq!(cache.digest(), digest(&raw), "{case}: the old bytes");
        cache.refresh(&path, later(), fstat).unwrap();
        assert_eq!(cache.digest(), digest(&new), "{case}");
    }
}

#[test]
fn warm_views_follow_receipt_and_barrier_writes() {
    let (_runtime, dir) = scratch();
    let f = Fixture::at(dir.path().join("frames.json"), 83850004, true);
    f.history.note_native_any_key(NS, &f.ticket).unwrap();
    let view = || {
        let mut seen = f.history.native_classification_registrations().unwrap();
        seen.remove(0)
    };
    assert!(view().receipts.is_empty() && view().candidate);
    let stamp = native::registrations_fingerprint(&[view()]).unwrap();
    f.history
        .try_native_receipt(
            NS,
            &f.ticket,
            ("user", "row", (0, 4), 4, &hash(FRAME)),
            &stamp,
        )
        .unwrap();
    assert_eq!(view().receipts, ["row"], "a control transaction's write");
    let other = Fixture::at(dir.path().join("other.json"), 83850007, true);
    f.history.prepare(NS, &other.input).unwrap();
    f.history.prepare_native(NS, &other.ticket).unwrap();
    let revisions = || {
        [other.ticket.channel_id, 83850008].map(|c| {
            f.history
                .native_classification_revision_for_channel(c)
                .unwrap()
        })
    };
    let before = revisions();
    let barrier = bar(&f);
    let opened = revisions();
    let barred = view();
    assert!(!barred.candidate && barred.barrier == Some(barrier));
    let outcome = Fixture::outcome(Disposition::Cancelled);
    assert!(
        f.history
            .record_native_outcome(NS, &f.ticket, &outcome)
            .unwrap()
    );
    let settled = revisions();
    assert!(
        f.history
            .ack_native_cleanup(NS, &f.ticket, &outcome)
            .unwrap()
    );
    let completed = revisions();
    for i in 0..2 {
        assert_ne!(before[i], opened[i]);
        assert_ne!(opened[i], settled[i]);
        assert_ne!(settled[i], completed[i]);
    }
}

#[test]
fn a_stored_barrier_is_validated_on_every_call_beside_kept_registrations() {
    let (_runtime, dir) = scratch();
    let path = dir.path().join("frames.json");
    let barred = Fixture::at(path.clone(), 83850005, true);
    bar(&barred);
    Fixture::at(path, 83850006, true);
    let transcript = barred.ticket.source.as_ref().unwrap().transcript.clone();
    let aside = transcript.with_extension("aside");
    let derived = || barred.history.cached.lock().unwrap().derived;
    let mut seen = Vec::new();
    for gone in [false, false, true, false] {
        if gone {
            std::fs::rename(&transcript, &aside).unwrap();
        }
        let before = derived();
        let view = barred.history.native_classification_registrations();
        seen.push((view.ok().map(|view| view.len()), derived() - before));
        if gone {
            std::fs::rename(&aside, &transcript).unwrap();
        }
    }
    // The barred source is checked on every call, so a missing transcript still fails it, but
    // neither registration is derived again for the same generation.
    assert_eq!(seen, [(Some(2), 2), (Some(2), 0), (None, 0), (Some(2), 0)]);

    // A write to the barred settlement derives it at once; the other registration stays kept.
    let barrier = |view: &[native::Shared]| {
        let found = view.iter().find(|r| r.ticket == barred.ticket).unwrap();
        found.barrier.is_some()
    };
    assert!(barrier(
        &barred
            .history
            .native_classification_registrations()
            .unwrap()
    ));
    let outcome = Fixture::outcome(Disposition::Cancelled);
    assert_eq!(
        barred
            .history
            .record_native_outcome(NS, &barred.ticket, &outcome),
        Ok(true)
    );
    let before = derived();
    let view = barred
        .history
        .native_classification_registrations()
        .unwrap();
    assert_eq!(derived() - before, 1);
    assert!(!barrier(&view), "a settled barrier is no longer offered");
}

#[test]
fn a_renumbered_barrier_leaves_another_channels_classification_readable() {
    let (_runtime, dir) = scratch();
    let path = dir.path().join("frames.json");
    let barred = Fixture::at(path.clone(), 85360003, true);
    bar(&barred);
    let history = &barred.history;
    let other = Fixture::at(dir.path().join("other.json"), 85360004, true);
    history.prepare(NS, &other.input).unwrap();
    history.prepare_native(NS, &other.ticket).unwrap();

    let transcript = &barred.ticket.source.as_ref().unwrap().transcript;
    let original = transcript.with_extension("original");
    let contents = std::fs::read(transcript).unwrap();
    let check = |completed| {
        std::fs::rename(transcript, &original).unwrap();
        for replaced in [false, true] {
            if replaced {
                std::fs::write(transcript, &contents).unwrap();
                assert_ne!(stat(transcript).ino, stat(&original).ino);
            }
            assert!(
                history
                    .native_classification_for_channel(barred.ticket.channel_id)
                    .is_err()
            );
            assert!(history.native_classification_registrations().is_err());
            let view = history.native_classification_for_channel(other.ticket.channel_id);
            if completed {
                let view = view.expect("completed barrier must leave the other channel readable");
                assert_eq!(view.registrations.len(), 1);
                assert_eq!(view.registrations[0].ticket, other.ticket);
            } else {
                assert!(view.is_err(), "open barrier must remain strict");
            }
        }
        std::fs::rename(&original, transcript).unwrap();
    };

    check(false);
    let outcome = Fixture::outcome(Disposition::Cancelled);
    assert_eq!(
        history.record_native_outcome(NS, &barred.ticket, &outcome),
        Ok(true)
    );
    assert_eq!(
        history.ack_native_cleanup(NS, &barred.ticket, &outcome),
        Ok(true)
    );
    check(true);

    let raw = history.json().unwrap().to_string();
    let [dev, ino] = barred.ticket.source.as_ref().unwrap().file;
    let [stored, renumbered] = [json!([dev, ino]), json!([dev + 1, ino])].map(|f| f.to_string());
    std::fs::write(&path, raw.replace(&stored, &renumbered)).unwrap();
    let view = Registry::at(path)
        .native_classification_for_channel(other.ticket.channel_id)
        .unwrap();
    assert_eq!(view.registrations.len(), 1);
    assert_eq!(view.registrations[0].ticket, other.ticket);
}

#[test]
fn deleted_settled_barrier_does_not_block_native_classification_after_restart() {
    let (_runtime, dir) = scratch();
    let path = dir.path().join("frames.json");
    let channel = 84710001;
    let old = Fixture::at(path.clone(), channel, true);
    bar(&old);
    let outcome = Fixture::outcome(Disposition::Cancelled);
    assert!(
        old.history
            .record_native_outcome(NS, &old.ticket, &outcome)
            .unwrap()
    );
    assert!(
        old.history
            .ack_native_cleanup(NS, &old.ticket, &outcome)
            .unwrap()
    );
    old.history
        .project(
            &json!({"namespace":NS,"head_injection":null,"retained_inputs":[],
            "terminal_identities":[{"identity":old.ticket.key["identity"]}]}),
        )
        .unwrap();
    assert_eq!(
        old.history.json().unwrap()["passive"][0]["state"],
        "settled"
    );
    std::fs::remove_file(path.with_extension("jsonl")).unwrap();

    let restarted = Registry::at(path);
    let next = Fixture::at_message(
        dir.path().join("next.json"),
        channel,
        channel + 2,
        true,
        json!({"host":"herdr","owner":"fixture-pane","execution_nonce":"incarnation-2"}),
    );
    restarted.prepare(NS, &next.input).unwrap();
    restarted.prepare_native(NS, &next.ticket).unwrap();
    let view = restarted
        .native_classification_for_channel(channel)
        .unwrap();
    assert!(
        view.registrations
            .iter()
            .any(|r| r.ticket == old.ticket && !r.candidate && r.barrier.is_none())
    );
    assert!(
        view.registrations
            .iter()
            .any(|r| r.ticket == next.ticket && r.candidate)
    );
    assert!(
        !restarted
            .native_classification_for_channel(channel)
            .unwrap()
            .has_open_barrier
    );
}

#[test]
fn not_sent_is_classified_without_opening_a_native_candidate() {
    let (_runtime, dir) = scratch();
    let path = dir.path().join("frames.json");
    let f = Fixture::at(path.clone(), 83850050, true);
    f.history.try_native_not_sent(NS, &f.ticket).unwrap();
    let restarted = Registry::at(path);
    assert!(
        restarted
            .native_evidence_registrations()
            .unwrap()
            .is_empty()
    );
    let classified = restarted.native_classification_registrations().unwrap();
    assert_eq!(classified.len(), 1);
    assert!(!classified[0].candidate && classified[0].barrier.is_none());
    assert!(restarted.note_native_any_key(NS, &f.ticket).is_err());
}

#[test]
fn rejected_native_receipt_keeps_a_twelve_megabyte_history_warm() {
    let (_runtime, dir) = scratch();
    let path = dir.path().join("frames.json");
    let f = Fixture::at(path.clone(), 83850055, true);
    f.history.note_native_any_key(NS, &f.ticket).unwrap();
    let mut synthetic = f.history.json().unwrap();
    synthetic["live"][0]["registration"]["native_settlement"]["fixture_padding"] =
        json!("a".repeat(12_000_000));
    let raw = synthetic.to_string();
    std::fs::write(&path, &raw).unwrap();

    let history = Registry::at(path.clone());
    assert_eq!(history.json().unwrap()["version"], synthetic["version"]);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
    history
        .cached
        .lock()
        .unwrap()
        .refresh(&path, later(), fstat)
        .unwrap();
    let cache_stamp = || {
        let cache = history.cached.lock().unwrap();
        (
            cache.reads,
            cache.derived,
            cache.revision().unwrap(),
            cache.kept.as_ref().unwrap().stamp.clone(),
        )
    };
    let view = history.native_classification_registrations().unwrap();
    assert!(view[0].receipts.is_empty());
    let before = cache_stamp();
    assert!(before.3.is_some());

    let frame_hash = hash(FRAME);
    let receipt = ("user", "membership", (0, 4), 4, frame_hash.as_str());
    assert_eq!(
        history
            .try_native_receipt(NS, &f.ticket, receipt, "stale")
            .unwrap_err(),
        "native receipt registrations superseded"
    );
    assert!(
        history.native_classification_registrations().unwrap()[0]
            .receipts
            .is_empty()
    );
    assert_eq!(cache_stamp(), before);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
    eprintln!(
        "synthetic receipt history bytes={} tick_reads={}",
        raw.len(),
        cache_stamp().0 - before.0
    );

    assert_eq!(
        history
            .try_control_transaction_checked::<(), ()>(
                &f.ticket,
                |_| Ok(()),
                |state, ()| {
                    state.version = 2;
                    Err("fixture control refused".into())
                },
            )
            .unwrap_err(),
        "fixture control refused"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
    assert_eq!(history.json().unwrap()["version"], synthetic["version"]);

    let expected = native::registrations_fingerprint(&view).unwrap();
    history
        .try_native_receipt(NS, &f.ticket, receipt, &expected)
        .unwrap();
    assert_eq!(
        history.native_classification_registrations().unwrap()[0].receipts,
        ["membership"]
    );
    assert_ne!(cache_stamp().2, before.2);
}

#[test]
fn native_durability_read_refreshes_the_cache_after_external_replacement() {
    let (_runtime, dir) = scratch();
    let path = dir.path().join("frames.json");
    let f = Fixture::at(path.clone(), 83850052, true);
    let mut cache = f.history.cached.lock().unwrap();
    cache.refresh(&path, later(), fstat).unwrap();
    let raw = std::fs::read_to_string(&path).unwrap();
    let before = cache.reads;
    drop(cache);
    use crate::services::discord::runtime_store::durable_publish::flush_probe::{
        Plan, Step, Watch,
    };
    let watch = Watch::new(&path, Plan::default());
    for _ in 0..2 {
        assert!(
            f.history
                .try_native_settlement(NS, &f.ticket)
                .unwrap()
                .outcome
                .is_none()
        );
    }
    assert_eq!(f.history.cached.lock().unwrap().reads, before);
    assert!(watch.flushed(Step::ParentSync).is_empty());

    swapped(&path, &raw);
    assert!(
        f.history
            .try_native_settlement(NS, &f.ticket)
            .unwrap()
            .outcome
            .is_none()
    );
    assert_eq!(f.history.cached.lock().unwrap().reads, before + 1);
    assert_eq!(watch.flushed(Step::ParentSync).len(), 1);
    assert!(f.history.try_native_settlement(NS, &f.ticket).is_ok());
    assert_eq!(watch.flushed(Step::ParentSync).len(), 1);
}

#[test]
fn channel_views_derive_only_the_requested_channel_and_track_new_bytes() {
    let (_runtime, dir) = scratch();
    let path = dir.path().join("frames.json");
    let first = Fixture::at(path.clone(), 83850053, true);
    let second = Fixture::at(path.clone(), 83850054, true);
    let history = Registry::at(path.clone());
    history
        .cached
        .lock()
        .unwrap()
        .refresh(&path, later(), fstat)
        .unwrap();
    let initial = history.native_classification_revision().unwrap();
    history.transaction(|_| Ok(())).unwrap();
    assert_eq!(history.native_classification_revision().unwrap(), initial);
    assert_eq!(history.cached.lock().unwrap().reads, 1);
    let view = history
        .native_classification_for_channel(second.ticket.channel_id)
        .unwrap();
    assert_eq!(view.registrations.len(), 1);
    assert_eq!(view.registrations[0].ticket, second.ticket);
    assert_eq!(history.cached.lock().unwrap().derived, 1);
    let channel_revision = |channel| {
        history
            .native_classification_revision_for_channel(channel)
            .unwrap()
    };
    assert_eq!(channel_revision(second.ticket.channel_id), view.revision);
    let first_before = channel_revision(first.ticket.channel_id);
    first
        .history
        .try_native_not_sent(NS, &first.ticket)
        .unwrap();
    let changed = channel_revision(first.ticket.channel_id);
    assert_ne!(changed, first_before);
    let first_channel = history
        .native_classification_for_channel(first.ticket.channel_id)
        .unwrap();
    assert_eq!(first_channel.revision, changed);
    assert!(!first_channel.registrations[0].candidate);
    let unchanged = history
        .native_classification_for_channel(second.ticket.channel_id)
        .unwrap();
    assert_eq!(unchanged.revision, view.revision);
    assert_eq!(unchanged.registrations[0].ticket, second.ticket);
    assert_eq!(history.cached.lock().unwrap().derived, 2);

    let mut replacement = history.json().unwrap();
    replacement["live"][0]["registration"]["native_settlement"]["ticket"]["key"]["identity"]["primary"] =
        json!(83850999);
    swapped(&path, &replacement.to_string());
    let second_view = || history.native_classification_for_channel(second.ticket.channel_id);
    assert!(second_view().is_err());
    history.try_native_not_sent(NS, &second.ticket).unwrap();
    assert!(second_view().is_err());
    let mut restored = history.json().unwrap();
    restored["live"][0]["registration"]["native_settlement"]["ticket"] = json!(first.ticket);
    swapped(&path, &restored.to_string());
    let current = second_view().unwrap();
    assert_eq!(current.registrations[0].ticket, second.ticket);
    assert!(current.registrations[0].not_sent);
}

/// A write to one channel's registration leaves another channel's revision and derived results.
#[test]
fn another_channels_write_keeps_this_channels_view_and_revision() {
    let (_runtime, dir) = scratch();
    let path = dir.path().join("frames.json");
    let first = Fixture::at(path.clone(), 84710001, true);
    let second = Fixture::at(path, 84710002, true);
    let history = &first.history;
    let derived = || history.cached.lock().unwrap().derived;
    let view = |channel| history.native_classification_for_channel(channel).unwrap();
    let before = view(second.ticket.channel_id);
    assert_eq!(view(first.ticket.channel_id).registrations.len(), 1);
    let derived_before = derived();

    history.try_native_not_sent(NS, &first.ticket).unwrap();
    let after = view(second.ticket.channel_id);
    assert_eq!(after.revision, before.revision, "another channel's write");
    assert_eq!(
        serde_json::to_value(&after.registrations).unwrap(),
        serde_json::to_value(&before.registrations).unwrap()
    );
    assert_eq!(derived(), derived_before, "nothing derived again");
    let changed = view(first.ticket.channel_id);
    assert!(!changed.registrations[0].candidate);
    assert_eq!(derived(), derived_before + 1, "only the written item");
}

#[test]
fn a_write_and_the_next_channel_view_do_not_reencode_a_large_passive_history() {
    let (_runtime, dir) = scratch();
    let path = dir.path().join("frames.json");
    let f = Fixture::at(path.clone(), 80810001, true);
    let mut synthetic = f.history.json().unwrap();
    let registration = synthetic["live"][0]["registration"].clone();
    synthetic["passive"] = (0..2000)
        .map(|at| {
            let mut registration = registration.clone();
            registration["key"]["attempt"]["nonce"] = json!(format!("passive-{at}"));
            json!({"registration": registration, "entry": null, "state": "abandoned"})
        })
        .collect();
    let raw = synthetic.to_string();
    std::fs::write(&path, &raw).unwrap();
    let history = Registry::at(path);
    let channel = f.ticket.channel_id;
    history.native_classification_for_channel(channel).unwrap();
    history.transaction(|_| Ok(())).unwrap();
    history.native_classification_for_channel(channel).unwrap();

    let (_, work) = measure_work(None, || {
        history.try_native_not_sent(NS, &f.ticket).unwrap();
        let view = history.native_classification_for_channel(channel).unwrap();
        assert!(!view.registrations[0].candidate);
    });
    let digested = work.digested;
    assert!(digested > 0, "the measured write hashes input");
    assert!(
        digested < raw.len() as u64 / 10,
        "digested {digested} bytes of a {} byte history",
        raw.len()
    );
}

fn passive_history(path: &Path, f: &Fixture, others: usize) {
    let mut synthetic = f.history.json().unwrap();
    let bound = synthetic["live"][0].clone();
    let registration = bound["registration"].clone();
    let mut entry = bound;
    entry.as_object_mut().unwrap().remove("registration");
    let mut passive: Vec<Value> = (0..others)
        .map(|at| {
            let mut other = registration.clone();
            other["key"]["attempt"]["nonce"] = json!(format!("passive-{at}"));
            other.as_object_mut().unwrap().remove("native_settlement");
            json!({"registration": other, "entry": null, "state": "settled"})
        })
        .collect();
    passive.push(json!({"registration": registration, "entry": entry, "state": "retained"}));
    synthetic["live"] = json!([]);
    synthetic["passive"] = json!(passive);
    std::fs::write(path, synthetic.to_string()).unwrap();
}

#[test]
fn native_lookups_in_a_7000_entry_passive_history_do_not_scan_every_entry() {
    let (_runtime, dir) = scratch();
    let path = dir.path().join("frames.json");
    let f = Fixture::at(path.clone(), 80810301, true);
    passive_history(&path, &f, 7000);
    let history = Registry::at(path);
    let ticket = &f.ticket;
    history.ack_native_withdrawal_notice(NS, ticket).unwrap();
    history.native_settlement(NS, ticket).unwrap();

    let (_, measured) = measure_work(None, || {
        for _ in 0..20 {
            history.native_settlement(NS, ticket).unwrap();
            history.native_ticket(NS, &ticket.key).unwrap();
            history.native_boot_record(NS, ticket).unwrap();
            history.source(NS, &ticket.key).unwrap();
        }
        let outcome = Fixture::outcome(Disposition::Executed);
        assert!(history.record_native_outcome(NS, ticket, &outcome).unwrap());
        assert_eq!(
            history.native_settlement(NS, ticket).unwrap().outcome,
            Some(outcome)
        );
    });
    let work = measured.key_ops;
    assert!(work > 0, "the measured lookups compare or hash keys");
    assert!(
        work < 7000,
        "82 lookups did {work} key comparisons or hashes"
    );
}

type Found<'a> = Option<(&'a Registration, Option<&'a Entry>)>;

fn linear<'a>(state: &'a Snapshot, namespace: &str, key: &Value) -> (Found<'a>, bool) {
    let same = |r: &Registration| r.namespace == namespace && r.key == *key;
    let found = (state.live.iter().map(|b| (&b.registration, Some(&b.entry))))
        .chain(state.planned.iter().map(|r| (r, None)))
        .chain(
            (state.passive.iter())
                .filter_map(|p| p.registration.as_ref().map(|r| (r, p.entry.as_ref()))),
        )
        .find(|(r, _)| same(r));
    let abandoned = state
        .passive
        .iter()
        .any(|p| p.state == collision::ABANDONED && p.registration.as_ref().is_some_and(same));
    (found, abandoned)
}

fn assert_indexed_is_linear(state: &Snapshot, probes: &[(String, Value)]) {
    let address = |found: Found<'_>| {
        found.map(|(r, e)| (r as *const Registration, e.map(|e| e as *const Entry)))
    };
    for (namespace, key) in probes {
        let (expected, abandoned) = linear(state, namespace, key);
        let at = format!("{namespace} {key}");
        assert_eq!(
            address(state.locate(namespace, key)),
            address(expected),
            "{at}"
        );
        assert_eq!(state.abandoned(namespace, key), abandoned, "{at}");
    }
}

#[test]
fn indexed_lookups_answer_what_a_linear_scan_answers_through_every_mutation() {
    let (_runtime, dir) = scratch();
    let path = dir.path().join("frames.json");
    let f = Fixture::at(path.clone(), 80810302, true);
    passive_history(&path, &f, 64);
    let mut cache = Cache::default();
    cache.refresh(&path, later(), fstat).unwrap();
    let state = cache.state_mut().unwrap();
    let template = state.passive[0].clone();
    let key_of = |p: &Digested<Passive>| p.registration.as_ref().unwrap().key.clone();
    let with_key = |key: &Value, state: &str| {
        let mut passive = template.clone();
        passive.registration.as_mut().unwrap().key = key.clone();
        passive.state = state.into();
        passive
    };
    let (mut renamed, mut added) = (key_of(&template), key_of(&template));
    renamed["attempt"]["nonce"] = json!("renamed");
    added["attempt"]["nonce"] = json!("added");
    let mut probes: Vec<(String, Value)> = (state.passive.iter())
        .map(|p| (NS.to_string(), key_of(p)))
        .collect();
    let duplicate = probes[5].1.clone();
    probes.extend([
        ("other".into(), key_of(&template)),
        (NS.into(), renamed.clone()),
        (NS.into(), added.clone()),
    ]);
    assert_indexed_is_linear(state, &probes);

    state.passive.push(with_key(&added, collision::ABANDONED));
    assert_indexed_is_linear(state, &probes);
    state.passive.push(with_key(&duplicate, "settled"));
    assert_indexed_is_linear(state, &probes);
    state.passive.item_mut(3).registration.as_mut().unwrap().key = renamed;
    assert_indexed_is_linear(state, &probes);
    state.passive.item_mut(5).state = collision::ABANDONED.into();
    assert_indexed_is_linear(state, &probes);
    state.passive.item_mut(7).registration = None;
    assert_indexed_is_linear(state, &probes);
    state.passive.remove(0);
    state.planned.push(template.registration.clone().unwrap());
    assert_indexed_is_linear(state, &probes);
}

#[test]
fn index_work_is_lazy_unless_a_different_writer_is_observed() {
    let mut work = Views::default().work;
    let calls = Cell::new(0);
    let reencoded = || {
        calls.set(calls.get() + 1);
        true
    };

    work.visit(7, reencoded);
    assert_eq!(calls.get(), 0);
    let (_, measured) = measure_work(Some(7), || {
        work.visit(7, reencoded);
        assert_eq!(calls.get(), 0);
        work.visit(8, reencoded);
        assert_eq!(calls.get(), 1);
        work.rebuild();
        work.channel_digest(7, 2);
        work.channel_digest(8, 3);
    });
    let index = measured.index.unwrap();
    assert_eq!(
        (
            index.rebuilds,
            index.visits,
            index.reencoded,
            index.digest_inputs
        ),
        (1, 1, 1, 3)
    );
    work.visit(7, reencoded);
    assert_eq!(calls.get(), 1);
}

fn thread_cpu() -> Duration {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: time is writable and valid for the duration of clock_gettime.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
    assert_eq!(rc, 0);
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

#[test]
fn a_native_write_keeps_other_writers_history_indexed() {
    let (_runtime, dir) = scratch();
    let writer = 83850001;
    let f = Fixture::at(dir.path().join("frames.json"), writer, false);
    let history = &f.history;
    history
        .transaction(|state| {
            for at in 1..7474 {
                let mut bound = state.live[0].clone();
                let r = &mut bound.registration;
                bound.entry.id = format!("history-{at}");
                r.key["attempt"]["nonce"] = json!(bound.entry.id);
                let message = writer + 1 + at;
                r.key["identity"]["primary"] = json!(message);
                r.key["identity"]["sources"][0]["message_id"] = json!(message);
                let s = r.native_settlement.as_mut().unwrap();
                s.ticket.key = r.key.clone();
                s.ticket.channel_id = writer + at % 44;
                if at < 44 {
                    state.live.push(bound);
                } else {
                    s.outcome = Some(Fixture::outcome(Disposition::Executed));
                    s.cleanup_complete = true;
                    let mut passive = Passive {
                        registration: Some(bound.registration),
                        entry: Some(bound.entry),
                        state: "settled".into(),
                        retired_at: None,
                    };
                    passive.compact();
                    state.passive.push(passive.into());
                }
            }
            Ok(())
        })
        .unwrap();
    let other = writer + 1;
    let (before, own) = {
        let mut cache = history.cached.lock().unwrap();
        (
            cache.channel_revision(other).unwrap(),
            cache.channel_revision(writer).unwrap(),
        )
    };
    let ((after, cpu), measured) = measure_work(Some(writer), || {
        history.try_native_not_sent(NS, &f.ticket).unwrap();
        let mut cache = history.cached.lock().unwrap();
        let start = thread_cpu();
        let after = cache.channel_revision(other).unwrap();
        (after, thread_cpu() - start)
    });
    let work = measured.index.unwrap();
    eprintln!(
        "history=7474 writers=44 index_cpu_ns={} {work:?}",
        cpu.as_nanos()
    );
    assert_eq!(after, before);
    assert_eq!(
        (
            work.rebuilds,
            work.visits,
            work.reencoded,
            work.digest_inputs
        ),
        (0, 0, 0, 0)
    );
    let mut cache = history.cached.lock().unwrap();
    assert_ne!(cache.channel_revision(writer).unwrap(), own);
}

#[test]
fn classification_follows_the_surviving_ticket_after_projection_and_deletion() {
    let (_runtime, dir) = scratch();
    let first = Fixture::at(path().unwrap(), 83850101, true);
    let history = &first.history;
    let next = Fixture::at_target(
        dir.path().join("next.json"),
        83850102,
        true,
        json!({"host":"tmux","owner":"history-pane","root":"/tmp","execution_nonce":"spawn"}),
    );
    let outcome = Fixture::outcome(Disposition::Cancelled);
    assert!(
        history
            .record_native_outcome(NS, &first.ticket, &outcome)
            .unwrap()
    );
    assert!(
        history
            .ack_native_cleanup(NS, &first.ticket, &outcome)
            .unwrap()
    );
    let view = |channel| {
        history
            .native_classification_for_channel(channel)
            .unwrap()
            .registrations
    };
    let channel = next.ticket.channel_id;
    assert!(view(channel).is_empty());
    history.prepare(NS, &next.input).unwrap();
    history.prepare_native(NS, &next.ticket).unwrap();
    assert_eq!(view(channel)[0].ticket, next.ticket);
    history
        .project(&json!({"namespace": NS,
        "terminal_identities":[{"identity":first.ticket.key["identity"]}]}))
        .unwrap();
    assert_eq!(view(channel)[0].ticket, next.ticket);
    assert_eq!(view(first.ticket.channel_id)[0].ticket, first.ticket);
    std::fs::File::options()
        .write(true)
        .open(&first.ticket.source.as_ref().unwrap().transcript)
        .unwrap()
        .set_modified(SystemTime::now() - 2 * retention::RETENTION)
        .unwrap();
    Registry::prune_idle().unwrap();
    assert!(view(first.ticket.channel_id).is_empty());
    history.try_native_not_sent(NS, &next.ticket).unwrap();
    assert!(view(first.ticket.channel_id).is_empty());
    let remaining = view(channel);
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].ticket, next.ticket);
    assert!(remaining[0].not_sent);
}

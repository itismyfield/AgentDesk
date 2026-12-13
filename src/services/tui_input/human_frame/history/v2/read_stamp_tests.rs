use super::super::native::{Disposition, barrier::Barrier};
use super::super::native_support::Fixture;
use super::*;
use std::io::Write;

const NS: &str = "native-fixture";
const FRAME: &str = "한국어 원본 입력";

thread_local! { static DIGESTED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) }; }

pub(in super::super) fn record_digest(hasher: &blake3::Hasher) {
    DIGESTED.with(|digested| digested.set(digested.get() + hasher.count()));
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

/// A fixture history, the cache that keeps its stamp under a later clock, and its bytes.
fn kept(dir: &Path, channel: u64) -> (PathBuf, Cache, String) {
    let path = dir.join(format!("{channel}.json"));
    Fixture::at(path.clone(), channel, true);
    let mut cache = Cache::default();
    for _ in 0..2 {
        cache.refresh(&path, later(), fstat).unwrap();
    }
    assert_eq!(cache.reads, 1, "a settled stamp is kept");
    let raw = std::fs::read_to_string(&path).unwrap();
    assert_eq!(cache.digest(), Some(blake3::hash(raw.as_bytes())));
    (path, cache, raw)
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

/// Replaces the file with another inode that has the old length and mtime.
fn swapped(path: &Path, new: &str) {
    let old = stat(path);
    let next = path.with_extension("next");
    std::fs::write(&next, new).unwrap();
    let file = std::fs::File::options().write(true).open(&next).unwrap();
    file.set_modified(old.modified).unwrap();
    std::fs::rename(&next, path).unwrap();
    let now = stat(path);
    assert_eq!((now.len, now.modified), (old.len, old.modified));
    assert_ne!(now.ino, old.ino);
}

fn fixture_settlement(history: &Registry, f: &Fixture, edit: impl FnOnce(&mut native::Settlement)) {
    history
        .transaction(|state| {
            let at = state.live.find(NS, &f.ticket.key).unwrap();
            let mut bound = state.live.item_mut(at);
            let value = bound.registration.native_settlement.get_or_insert_with(|| {
                serde_json::from_value(json!({"ticket": f.ticket})).unwrap()
            });
            edit(value);
            Ok(())
        })
        .unwrap();
}

fn notice(history: &Registry, channel: u64) -> Result<Vec<native::Shared>, String> {
    history
        .native_notice_registrations(channel, |_| true)
        .map(|records| records.into_iter().map(|(r, _)| r).collect())
}

fn bar(f: &Fixture) -> Barrier {
    let transcript = &f.ticket.source.as_ref().unwrap().transcript;
    let receipt = (transcript.as_path(), 0, "user", Some("own"), FRAME);
    assert_eq!(f.history.receipt(NS, &f.ticket.key, receipt), Some(true));
    let seen = notice(&f.history, f.ticket.channel_id).unwrap();
    let barrier: Barrier = serde_json::from_value(json!({"namespace":NS,"ticket":f.ticket,
        "membership_range":[0,4],"membership_row":"own","foreign_range":[4,8],"foreign_row":"stop",
        "foreign_hashes":["foreign"],"through":8,
        "registrations_fingerprint":native::registrations_fingerprint(&seen).unwrap()}))
    .unwrap();
    fixture_settlement(&f.history, f, |s| {
        s.extra.insert("any_key".into(), json!(true));
        s.extra
            .insert("foreign_prompt_barrier".into(), json!(barrier));
    });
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
        assert!(cache.state().is_some());
    }
    assert_eq!(cache.reads, 4);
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
        let (path, _, raw) = kept(dir.path(), 83850030 + at as u64);
        let new = raw.replace(NS, "native-fixturX");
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
    let view = || notice(&f.history, f.ticket.channel_id).unwrap().remove(0);
    assert!(view().receipts.is_empty() && view().candidate);
    let barrier = bar(&f);
    let barred = view();
    assert_eq!(barred.receipts, ["own"]);
    assert!(!barred.candidate && barred.barrier == Some(barrier));

    fixture_settlement(&f.history, &f, |s| {
        s.outcome = Some(Fixture::outcome(Disposition::Cancelled));
        s.cleanup_complete = true;
    });
    let settled = view();
    assert_eq!(settled.receipts, ["own"]);
    assert!(!settled.candidate && settled.barrier.is_none());
}

#[test]
fn a_stored_barrier_is_validated_on_every_call_beside_kept_registrations() {
    let (_runtime, dir) = scratch();
    let path = dir.path().join("frames.json");
    let barred = Fixture::at(path.clone(), 83850005, true);
    bar(&barred);
    let other = Fixture::at(path, 83850006, true);
    let transcript = barred.ticket.source.as_ref().unwrap().transcript.clone();
    let aside = transcript.with_extension("aside");
    let view = || notice(&barred.history, barred.ticket.channel_id);
    assert!(view().unwrap()[0].barrier.is_some());

    std::fs::rename(&transcript, &aside).unwrap();
    assert!(view().is_err());
    assert_eq!(
        notice(&barred.history, other.ticket.channel_id).unwrap()[0].ticket,
        other.ticket
    );
    std::fs::rename(&aside, &transcript).unwrap();
    assert!(view().unwrap()[0].barrier.is_some());

    fixture_settlement(&barred.history, &barred, |s| {
        s.outcome = Some(Fixture::outcome(Disposition::Cancelled));
    });
    assert!(view().unwrap()[0].barrier.is_none());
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
    fixture_settlement(history, &other, |_| {});

    let transcript = &barred.ticket.source.as_ref().unwrap().transcript;
    let original = transcript.with_extension("original");
    let contents = std::fs::read(transcript).unwrap();
    std::fs::rename(transcript, &original).unwrap();
    for replaced in [false, true] {
        if replaced {
            std::fs::write(transcript, &contents).unwrap();
            assert_ne!(stat(transcript).ino, stat(&original).ino);
        }
        assert!(notice(history, barred.ticket.channel_id).is_err());
        assert_eq!(
            notice(history, other.ticket.channel_id).unwrap()[0].ticket,
            other.ticket
        );
    }
    std::fs::rename(&original, transcript).unwrap();
    assert!(
        notice(history, barred.ticket.channel_id).unwrap()[0]
            .barrier
            .is_some()
    );
}

#[test]
fn deleted_settled_barrier_does_not_block_native_classification_after_restart() {
    let (_runtime, dir) = scratch();
    let path = dir.path().join("frames.json");
    let channel = 84710001;
    let old = Fixture::at(path.clone(), channel, true);
    bar(&old);
    fixture_settlement(&old.history, &old, |s| {
        s.outcome = Some(Fixture::outcome(Disposition::Cancelled));
        s.cleanup_complete = true;
    });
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
    fixture_settlement(&restarted, &next, |_| {});
    let seen = restarted
        .native_notice_registrations(channel, |ticket| ticket.source == next.ticket.source)
        .unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0.ticket, next.ticket);
    assert!(seen[0].0.candidate);
}

#[test]
fn not_sent_is_classified_without_opening_a_native_candidate() {
    let (_runtime, dir) = scratch();
    let path = dir.path().join("frames.json");
    let f = Fixture::at(path.clone(), 83850050, true);
    fixture_settlement(&f.history, &f, |s| {
        s.extra.insert("not_sent".into(), json!(true));
    });
    let restarted = Registry::at(path);
    let seen = notice(&restarted, f.ticket.channel_id).unwrap();
    assert_eq!(seen.len(), 1);
    assert!(seen[0].not_sent);
    assert!(!seen[0].candidate && seen[0].barrier.is_none());
}

#[test]
fn channel_views_derive_only_the_requested_channel_and_track_new_bytes() {
    let (_runtime, dir) = scratch();
    let path = dir.path().join("frames.json");
    let first = Fixture::at(path.clone(), 83850053, true);
    let second = Fixture::at(path.clone(), 83850054, true);
    let history = Registry::at(path.clone());
    let view = |channel| notice(&history, channel);
    let read_count = || history.cached.lock().unwrap().reads;
    history
        .cached
        .lock()
        .unwrap()
        .refresh(&path, later(), fstat)
        .unwrap();
    assert_eq!(
        view(second.ticket.channel_id).unwrap()[0].ticket,
        second.ticket
    );
    assert_eq!(read_count(), 1);

    let mut replacement = history.json().unwrap();
    replacement["live"][0]["registration"]["native_settlement"]["ticket"]["key"]["identity"]["primary"] =
        json!(83850999);
    swapped(&path, &replacement.to_string());
    assert!(view(first.ticket.channel_id).is_err());
    assert_eq!(
        view(second.ticket.channel_id).unwrap()[0].ticket,
        second.ticket
    );
    replacement["live"][0]["registration"]["native_settlement"]["ticket"] = json!(first.ticket);
    replacement["live"][0]["registration"]["native_settlement"]["not_sent"] = json!(true);
    std::fs::write(&path, replacement.to_string()).unwrap();
    assert!(view(first.ticket.channel_id).unwrap()[0].not_sent);
    assert!(!view(second.ticket.channel_id).unwrap()[0].not_sent);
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
    notice(&history, channel).unwrap();
    history.transaction(|_| Ok(())).unwrap();
    notice(&history, channel).unwrap();

    DIGESTED.with(|digested| digested.set(0));
    fixture_settlement(&history, &f, |s| {
        s.extra.insert("not_sent".into(), json!(true));
    });
    let view = notice(&history, channel).unwrap();
    assert!(!view[0].candidate);
    let digested = DIGESTED.with(std::cell::Cell::get);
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
    let transcript = &ticket.source.as_ref().unwrap().transcript;
    history.source(NS, &ticket.key).unwrap();
    assert!(history.registered(NS, &ticket.key, transcript, FRAME));

    let before = super::slots::tests::key_work();
    for _ in 0..40 {
        assert_eq!(
            history.source(NS, &ticket.key).unwrap(),
            *ticket.source.as_ref().unwrap()
        );
        assert!(history.registered(NS, &ticket.key, transcript, FRAME));
    }
    let work = super::slots::tests::key_work() - before;
    assert!(
        work < 7000,
        "80 lookups did {work} key comparisons or hashes"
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
fn classification_follows_the_surviving_ticket_after_projection_and_deletion() {
    let (_runtime, dir) = scratch();
    let first = Fixture::at(dir.path().join("frames.json"), 83850101, true);
    let history = &first.history;
    let next = Fixture::at_target(
        dir.path().join("next.json"),
        83850102,
        true,
        json!({"host":"tmux","owner":"history-pane","root":"/tmp","execution_nonce":"spawn"}),
    );
    fixture_settlement(history, &first, |s| {
        s.outcome = Some(Fixture::outcome(Disposition::Cancelled));
        s.cleanup_complete = true;
    });
    let view = |channel| notice(history, channel).unwrap();
    let channel = next.ticket.channel_id;
    assert!(view(channel).is_empty());
    history.prepare(NS, &next.input).unwrap();
    fixture_settlement(history, &next, |_| {});
    assert_eq!(view(channel)[0].ticket, next.ticket);
    history
        .project(&json!({"namespace": NS,
        "terminal_identities":[{"identity":first.ticket.key["identity"]}]}))
        .unwrap();
    assert_eq!(view(channel)[0].ticket, next.ticket);
    assert_eq!(view(first.ticket.channel_id)[0].ticket, first.ticket);
    std::fs::remove_file(&first.ticket.source.as_ref().unwrap().transcript).unwrap();
    fixture_settlement(history, &next, |s| {
        s.extra.insert("not_sent".into(), json!(true));
    });
    assert!(view(first.ticket.channel_id).is_empty());
    let remaining = view(channel);
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].ticket, next.ticket);
    assert!(remaining[0].not_sent);
}

use super::*;

#[cfg(test)]
#[test]
fn i7441a2_dispatch_retention_boundary() {
    let now = DISK_TTL_MS + 10;
    for joined in [false, true] {
        let entry = |age| Entry {
            channel_id: 1,
            message_id: 2,
            at_epoch_ms: now - age,
            joined,
        };
        assert!(fresh(&entry(0), now));
        assert!(fresh(&entry(86_400_000 - 1), now));
        assert!(!fresh(&entry(86_400_000), now));
        assert!(!fresh(&entry(-1), now));
    }
}

#[test]
fn a_ring_terminal_answers_a_scan_until_its_ttl() {
    let provider = ProviderKind::Claude;
    let (channel, message) = (ChannelId::new(1), MessageId::new(2));
    record_joined(&provider, channel, message).unwrap();
    let path = path(&provider).unwrap();
    let at = load(&path)[0].at_epoch_ms;
    let found = |age| {
        live_at(load(&path), at + age)
            .any(|entry| entry.joined && entry.message_id == message.get())
    };
    assert!(found(15 * 60 * 1000));
    assert!(found(DISK_TTL_MS - 1));
    assert!(!found(DISK_TTL_MS));
}

#[test]
fn a_full_ring_drops_its_oldest_entry_and_a_rerecorded_message_keeps_one() {
    let provider = ProviderKind::Codex;
    let channel = ChannelId::new(1);
    let oldest = MessageId::new(2);
    let held = MessageId::new(3);
    record(&provider, channel, oldest, &[]).unwrap();
    record_joined(&provider, channel, held).unwrap();
    let batch: Vec<_> = (4..4 + DISK_CAP as u64).map(MessageId::new).collect();
    record(&provider, channel, batch[0], &batch[1..]).unwrap();
    assert!(joined(&provider, held));
    record_joined(&provider, channel, held).unwrap();
    let kept = read(&provider, channel);
    assert_eq!(kept.len(), DISK_CAP + 1);
    assert!(!kept.contains(&oldest.get()));
    assert!(kept.contains(&held.get()));
    assert_eq!(live(&provider).count(), kept.len());
}

#[cfg(unix)]
#[test]
fn a_writer_between_read_and_write_holds_the_second_writer_off() {
    use std::sync::mpsc;
    use std::time::Duration;

    let provider = ProviderKind::Antigravity;
    let channel = ChannelId::new(1);
    let (first, second) = (MessageId::new(2), MessageId::new(3));
    record(&provider, channel, first, &[]).unwrap();
    let (started, ready) = mpsc::channel();
    let (done, finished) = mpsc::channel();
    let (resume, parked) = mpsc::channel();
    let (enter, entered) = mpsc::channel();
    std::thread::scope(|scope| {
        let provider = &provider;
        scope.spawn(move || {
            update(provider, |_, _| {
                enter.send(()).unwrap();
                parked.recv_timeout(Duration::from_secs(10)).unwrap();
                true
            })
            .unwrap();
        });
        entered.recv_timeout(Duration::from_secs(10)).unwrap();
        scope.spawn(move || {
            started.send(()).unwrap();
            record_joined(provider, channel, second).unwrap();
            done.send(()).unwrap();
        });
        ready.recv_timeout(Duration::from_secs(10)).unwrap();
        let blocked = finished.recv_timeout(Duration::from_millis(500));
        resume.send(()).unwrap();
        assert_eq!(blocked, Err(mpsc::RecvTimeoutError::Timeout));
    });
    assert_eq!(
        read(&provider, channel),
        HashSet::from([first.get(), second.get()])
    );
    assert!(joined(&provider, second));
    assert!(!joined(&provider, first));
}

#[test]
fn an_unreadable_ring_is_replaced_by_the_new_entry() {
    let provider = ProviderKind::Claude;
    let path = path(&provider).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "not json").unwrap();
    let (channel, message) = (ChannelId::new(1), MessageId::new(2));
    record_joined(&provider, channel, message).unwrap();
    assert_eq!(read(&provider, channel), HashSet::from([message.get()]));
    assert!(joined(&provider, message));
}

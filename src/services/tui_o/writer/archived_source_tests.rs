use super::*;
use crate::services::tui_o::alarm::{AlarmHealth, AlarmRouter};
use crate::services::tui_o::writer::{ReaderConfig, rotation::Sources};
use std::time::SystemTime;

fn archive(path: &Path) {
    let mut name = path.as_os_str().to_os_string();
    name.push(".zst");
    // Live retirement uses its retained FD; boot must reject this invalid archive.
    std::fs::write(PathBuf::from(name), b"existence only").unwrap();
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn drained_archive_retires_without_alarm_and_restarts_into_a_new_source() {
    for readers in [None, Some(ReaderConfig { dormant: true })] {
        let (h, path, old, _) = started(&row("old", "already consumed"));
        let health = Arc::new(AlarmHealth::default());
        let router = Arc::new(AlarmRouter::new(None, None, health.clone()));
        let mut w = ChannelWriter::new(
            h.channel(),
            h.gate.clone(),
            h.port.clone(),
            h.lease.clone(),
            router.clone(),
        );
        let bindings = Arc::new(FakeBindings::new());
        w.store().set_binding_checkpoint(0).unwrap();
        let mut s = Sources::new(CHANNEL, ShadowProvider::Codex, bindings.clone());
        if let Some(config) = readers {
            s = s.with_readers(config);
        }
        let mut d = UnitDeriver::new(CHANNEL, ShadowProvider::Codex);
        let mut owed = VecDeque::new();
        s.resume(&mut w, &mut d, &mut owed).unwrap();
        archive(&path);
        let read = s.capture(&mut w, &mut d, &mut owed);
        if let Err(alarm) = read.as_ref() {
            w.stop(alarm.clone());
        }
        assert!(read.is_ok(), "drained archive must not halt: {read:?}");
        assert!(w.store().cursor(&old).unwrap().retired);
        assert!(health.current_at(std::time::Instant::now()).is_empty());
        drop((s, w));
        let mut w = ChannelWriter::new(
            h.channel(),
            h.gate.clone(),
            h.port.clone(),
            h.lease.clone(),
            router,
        );
        let mut s = Sources::new(CHANNEL, ShadowProvider::Codex, bindings.clone());
        if let Some(config) = readers {
            s = s.with_readers(config);
        }
        s.resume(&mut w, &mut d, &mut owed).unwrap();
        let (fresh_path, fresh) = transcript(&path, "fresh.jsonl", "s2", b"");
        let mut bind = bound(
            1,
            Some(&old),
            BindingTarget::Source(fresh.clone()),
            BindingCause::Startup,
            None,
        );
        bind.provider = ShadowProvider::Codex;
        bindings.commit(bind);
        s.follow(&mut w).unwrap();
        append(&fresh_path, concat!(
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"fresh\"}}\n",
            "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"id\":\"fresh-answer\",\"content\":[{\"type\":\"output_text\",\"text\":\"fresh reply\"}]}}\n",
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"fresh\"}}\n",
        ).as_bytes());
        s.capture(&mut w, &mut d, &mut owed).unwrap();
        while let Some(piece) = owed.pop_front() {
            w.deliver(&piece).await;
        }
        assert_eq!(h.port.posts(), ["fresh reply"]);
        assert!(health.current_at(std::time::Instant::now()).is_empty());
    }
}

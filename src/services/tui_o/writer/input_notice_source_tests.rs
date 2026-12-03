use super::*;
use crate::services::tui_o::writer::input_notices::Projection;

fn input(uuid: &str, prompt_id: &str) -> Vec<u8> {
    let mut line = serde_json::to_vec(&serde_json::json!({"type":"user","uuid":uuid,
        "promptId":prompt_id,"message":{"role":"user","content":"same request"}}))
    .unwrap();
    line.push(b'\n');
    line
}

#[tokio::test(start_paused = true)]
async fn adopted_root_projects_each_native_uuid_with_its_first_binding_on_replay() {
    let (harness, path, source, bindings) = started(b"");
    let first = input("root-one", "shared-hook");
    let second = input("root-two", "shared-hook");
    append(&path, &[first.clone(), second.clone()].concat());
    for replay in 0..2 {
        let mut writer = harness.writer();
        let mut sources = Sources::new(CHANNEL, ShadowProvider::Claude, bindings.clone());
        let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude)
            .with_input_notices(Projection::for_tests());
        let mut owed = RecordingOwe::default();
        sources
            .resume(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        sources.follow(&mut writer).unwrap();
        sources
            .capture(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        assert!(writer.store().rotation().unwrap().link(&source).is_none());
        let pieces: Vec<_> = owed
            .derived
            .iter()
            .filter_map(|derived| match derived {
                Derived::Piece(piece) if piece.unit_key.kind == UnitKind::InputNotice => {
                    Some(piece)
                }
                _ => None,
            })
            .collect();
        assert_eq!(pieces.len(), 2, "an adopted root must project both UUIDs");
        assert_eq!(pieces[0].unit_key.native_key, "root-one");
        assert_eq!(pieces[1].unit_key.native_key, "root-two");
        assert_eq!(pieces[0].payload, pieces[1].payload);
        for (piece, start, end) in [
            (pieces[0], 0, first.len()),
            (pieces[1], first.len(), first.len() + second.len()),
        ] {
            let origin = piece.notice_origin.as_ref().unwrap();
            assert_eq!(origin.record.source, source);
            assert_eq!(
                origin.record.start..origin.record.end,
                start as u64..end as u64
            );
            assert_eq!(origin.binding_seq, 1);
            assert_eq!(origin.logical_session, "tmux");
            assert_eq!(origin.execution_nonce, "nonce");
        }
        assert_eq!(
            writer.store().cursor(&source).unwrap().captured_through,
            std::fs::metadata(&path).unwrap().len()
        );
        assert!(harness.port.posts().is_empty());
        assert_eq!(writer.store().ledger().next_serial(), 0);
        if replay == 0 {
            let mut rebound = bound(
                2,
                Some(&source),
                BindingTarget::Source(source.clone()),
                BindingCause::Resume,
                None,
            );
            rebound.tmux_session = "new-logical-pane".into();
            rebound.execution_nonce = "nonce-new".into();
            bindings.commit(rebound);
        }
    }
}

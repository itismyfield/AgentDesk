#[cfg(test)]
mod boundary_manifests {
    use super::*;

    async fn persist_boundary_manifest(fixture: &Fixture, version: u32) -> PathBuf {
        let provider = ProviderKind::Claude;
        let channel = fixture.row.channel_id;
        let _o = cutover::test_override::force_channels(&[(
            channel,
            crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
        )]);
        bounded("capture pending manifest", capture(&provider, &fixture.row)).await;
        let pending_path = path(&provider, channel).unwrap();
        let mut stored: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&pending_path).unwrap()).unwrap();
        let old = &mut stored[0]["manifest"];
        old.as_object_mut().unwrap().remove("single_layout");
        old["version"] = json!(version);
        let thought = boundary_thought();
        let (pieces, labelled) =
            crate::services::tui_o::shadow::unit_plan::split_thinking(&thought, version);
        assert!(!labelled);
        assert_eq!(pieces.len(), 2);
        assert_eq!(pieces[0].1, 1994);
        let body_ends = [
            pieces[0].0.strip_suffix("\n```").unwrap().len() + 1,
            thought.len(),
        ];
        for (index, ((payload, _), body_end)) in pieces.into_iter().zip(body_ends).enumerate() {
            let piece = &mut old["pieces"][index];
            piece["payload"] = json!(payload);
            piece["body_end"] = json!(body_end);
            piece.as_object_mut().unwrap().remove("thinking_label");
        }
        std::fs::write(&pending_path, serde_json::to_vec(&stored).unwrap()).unwrap();
        pending_path
    }

    #[tokio::test]
    async fn persisted_v8_and_v9_boundary_manifests_settle_with_v10_receipts() {
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        let row = thinking_row("thought", &boundary_thought(), None);
        let provider = ProviderKind::Claude;
        for (channel, version) in [(854913, 8), (854914, 9)] {
            let (mut fixture, work) =
                spooled_rows(channel, vec![(row.clone(), row.clone(), [10, 10])]).await;
            let pending_path = persist_boundary_manifest(&fixture, version).await;
            let (_http, _guard) = bounded("pending manifest Discord fixture", fixture.http()).await;
            let shared = crate::services::discord::make_shared_data_for_tests();
            let before = std::fs::read(&pending_path).unwrap();
            bounded(
                "project before writer delivery",
                project(&shared, &provider, channel),
            )
            .await;
            assert!(
                std::fs::read(&pending_path).unwrap() == before,
                "unproved v{version} context changed"
            );
            assert!(read_ledger(&provider, channel).is_none());

            for item in work {
                assert_eq!(
                    bounded("thinking delivery", fixture.writer.deliver(&item)).await,
                    Step::Done
                );
            }
            bounded(
                "project persisted boundary manifest",
                project(&shared, &provider, channel),
            )
            .await;
            let ledger = read_ledger(&provider, channel).unwrap_or_else(|| {
                panic!("v{version} pending manifest did not settle from v10 receipts")
            });
            assert!(ledger.settled_ids().contains(&fixture.row.user_msg_id));
            assert!(read(&pending_path).unwrap().is_empty());
            assert_eq!(fixture.sends.load(std::sync::atomic::Ordering::SeqCst), 0);
            assert_eq!(fixture.port.messages.lock().unwrap().len(), 2);
        }
    }

    #[tokio::test]
    async fn persisted_v9_boundary_manifest_survives_spool_gc() {
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        let provider = ProviderKind::Claude;
        let mut outcomes = Vec::new();
        for (channel, published_version) in [(854921, 9), (854922, 10)] {
            let mut fixture =
                recorded_thinking(channel, &boundary_thought(), true, [published_version; 2]).await;
            let pending_path = persist_boundary_manifest(&fixture, 9).await;
            let before = std::fs::read(&pending_path).unwrap();
            let store = fixture.writer.store();
            assert_eq!(store.retained_segments(&fixture.source), 2);
            for _ in 0..2 {
                store.gc_oldest_segment(&fixture.source).unwrap();
            }
            assert_eq!(store.retained_segments(&fixture.source), 0);
            let (_http, _guard) = bounded("pending manifest Discord fixture", fixture.http()).await;
            let shared = crate::services::discord::make_shared_data_for_tests();
            bounded(
                "project after spool GC",
                project(&shared, &provider, channel),
            )
            .await;

            let settled = read_ledger(&provider, channel)
                .is_some_and(|ledger| ledger.settled_ids().contains(&fixture.row.user_msg_id));
            let retained = std::fs::read(&pending_path).unwrap() == before;
            let cleared = read(&pending_path).unwrap().is_empty();
            outcomes.push((published_version, settled, cleared, retained));
            assert_eq!(fixture.sends.load(std::sync::atomic::Ordering::SeqCst), 0);
            assert_eq!(fixture.port.messages.lock().unwrap().len(), 2);
        }
        assert_eq!(outcomes, [(9, true, true, false), (10, false, false, true)]);
    }
}

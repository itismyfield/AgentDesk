use super::*;

// Keep the previous reader executable to pin its handling of a newer persisted format.
impl TurnViewReconciler {
    pub(super) fn load_persisted_target_v3(
        &self,
        target: TurnViewTarget,
        shared: &SharedData,
        source: &'static str,
    ) -> Option<AppliedTarget> {
        let path = Self::persisted_target_path(target)?;
        let text = fs::read_to_string(&path).ok()?;
        let record = match serde_json::from_str::<PersistedTargetState>(&text) {
            Ok(record) => record,
            Err(error) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %error,
                    source,
                    "turn view persisted reaction state was malformed; deleting"
                );
                let _ = fs::remove_file(&path);
                return None;
            }
        };
        if !matches!(
            record.version,
            PERSISTED_STATE_VERSION
                | LEGACY_QUEUED_HOURGLASS_STATE_VERSION
                | QUEUED_MARKER_ONLY_STATE_VERSION
        ) || record.provider != shared.provider.as_str()
            || TurnViewTargetKind::from_str(&record.kind) != Some(target.kind)
            || record.channel_id != target.channel_id.get()
            || record.message_id != target.message_id.get()
        {
            tracing::warn!(
                path = %path.display(),
                version = record.version,
                provider = %record.provider,
                kind = %record.kind,
                channel_id = record.channel_id,
                message = record.message_id,
                source,
                "turn view persisted reaction state did not match target; deleting"
            );
            let _ = fs::remove_file(&path);
            return None;
        }
        let Some(recorded_applied) = TurnViewState::from_str(&record.applied) else {
            tracing::warn!(
                path = %path.display(),
                applied = %record.applied,
                source,
                "turn view persisted reaction state had unknown applied value; deleting"
            );
            let _ = fs::remove_file(&path);
            return None;
        };
        if recorded_applied == TurnViewState::None {
            let _ = fs::remove_file(&path);
            return None;
        }
        let identity = self.resolve_persisted_identity(&record, shared, source)?;
        let legacy_queue_reactions = match record.version {
            PERSISTED_STATE_VERSION if recorded_applied.is_queue_marker() => {
                vec![reaction_set::for_state(recorded_applied)[0]]
            }
            LEGACY_QUEUED_HOURGLASS_STATE_VERSION if recorded_applied.is_queue_marker() => vec![
                reaction_set::for_state(recorded_applied)[0],
                reaction_set::for_state(TurnViewState::Pending)[0],
            ],
            _ => Vec::new(),
        };
        let applied = if legacy_queue_reactions.is_empty() {
            recorded_applied
        } else {
            TurnViewState::None
        };
        let mut target = Self::applied_target(
            TurnViewOwner::new(record.owner_generation, record.owner_turn_id),
            applied,
            identity,
            record.start_attempt_id.map(TurnStartAttempt),
        );
        target.legacy_queue_reactions = legacy_queue_reactions;
        Some(target)
    }
}

#[tokio::test]
async fn previous_v3_reader_drops_v4_state_without_removing_its_mailbox() {
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_078_540, 100_000_000_078_541);
    let record =
        persisted_record_with_version(&shared, target, shared.provider.as_str(), "queued", 4);
    write_persisted(&record, target);
    let reconciler = TurnViewReconciler::default();
    reg_7832_seed_reactions(&reconciler, target, target.kind.identity_label(), &['📬']);
    let before = reconciler.ops();
    assert!(
        reconciler
            .load_persisted_target_v3(target, &shared, "test_previous_v3")
            .is_none()
    );
    assert!(!persisted_exists(target));
    assert_eq!(
        reconciler.ops(),
        before,
        "the old loader only deletes its state file"
    );
    assert_eq!(
        snapshot_reactions(&reconciler, target),
        vec![expected('📬', target.kind.identity_label())]
    );
}

#[tokio::test]
async fn persisted_queue_versions_distinguish_live_mailbox_from_legacy_mailbox() {
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    for version in [3, 4] {
        let target = target_with(
            100_000_000_078_530,
            100_000_000_078_530 + u64::from(version),
        );
        let record = persisted_record_with_version(
            &shared,
            target,
            shared.provider.as_str(),
            "queued",
            version,
        );
        write_persisted(&record, target);
        let reconciler = TurnViewReconciler::default();
        let loaded = reconciler
            .load_persisted_target(target, &shared, "test_queue_version")
            .unwrap();
        assert_eq!(
            loaded.applied,
            if version == 4 {
                TurnViewState::Queued
            } else {
                TurnViewState::None
            }
        );
        assert_eq!(
            loaded.legacy_queue_reactions,
            if version == 4 { vec![] } else { vec!['📬'] }
        );
        reg_7832_seed_reactions(&reconciler, target, target.kind.identity_label(), &['📬']);
        reconciler
            .note_queue_marker_removed(
                &shared,
                target,
                TurnViewOwner::new(record.owner_generation, record.owner_turn_id.clone()),
                TurnViewIdentity::Test("unused"),
                '📬',
                "test_queue_version_exit",
            )
            .await;
        assert!(
            snapshot_reactions(&reconciler, target).is_empty(),
            "version {version} exits cleanly"
        );
        assert!(!persisted_exists(target));
    }
}

// Guarded terminal calls: complete only the expected execution's pending hourglass.
mod guarded_terminal {
    use super::*;
    use crate::services::discord::queue_marker;
    use crate::services::turn_orchestrator::SourceMessageQueuedGeneration;

    // Stand-in for the guarded call: what today's unguarded completion does with the same request.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct TurnViewCapturedPending {
        owner_generation: u64,
    }
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct TurnViewTerminalExpect {
        episode_generation: u64,
        captured: Option<TurnViewCapturedPending>,
    }
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum TurnViewTerminalMark {
        Completed,
        Failed,
    }
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum TurnViewTerminalOutcome {
        Applied,
        Absent,
        AlreadyTerminal,
        ForeignAttempt,
        RetryableFailure,
    }
    async fn capture_intake_pending(
        shared: &Arc<SharedData>,
        channel_id: ChannelId,
        message_id: MessageId,
        _source: &'static str,
    ) -> Option<TurnViewCapturedPending> {
        let target = TurnViewTarget::intake_user_message(channel_id, message_id);
        let current = shared.turn_view_reconciler.targets.get(&target)?;
        Some(TurnViewCapturedPending {
            owner_generation: current.owner.generation,
        })
    }
    async fn note_intake_turn_terminal_if_pending(
        shared: &Arc<SharedData>,
        channel_id: ChannelId,
        message_id: MessageId,
        expect: TurnViewTerminalExpect,
        mark: TurnViewTerminalMark,
        source: &'static str,
    ) -> TurnViewTerminalOutcome {
        let generation = expect.episode_generation;
        let delivered = match mark {
            TurnViewTerminalMark::Completed => {
                note_intake_turn_completed_via_shared(
                    shared, channel_id, message_id, generation, source,
                )
                .await
            }
            TurnViewTerminalMark::Failed => {
                note_intake_turn_failed_via_shared(
                    shared, channel_id, message_id, generation, source,
                )
                .await
            }
        };
        let _ = [
            TurnViewTerminalOutcome::Absent,
            TurnViewTerminalOutcome::AlreadyTerminal,
            TurnViewTerminalOutcome::ForeignAttempt,
        ];
        if delivered {
            TurnViewTerminalOutcome::Applied
        } else {
            TurnViewTerminalOutcome::RetryableFailure
        }
    }

    const CHANNEL: u64 = 100_000_000_000_801;
    const MESSAGE_BASE: u64 = 100_000_000_000_000;

    fn ids(message: u64) -> (ChannelId, MessageId, TurnViewTarget) {
        let message_id = MessageId::new(MESSAGE_BASE + message);
        let channel_id = ChannelId::new(CHANNEL);
        let target = TurnViewTarget::intake_user_message(channel_id, message_id);
        (channel_id, message_id, target)
    }

    fn process() -> Arc<SharedData> {
        crate::services::discord::make_shared_data_for_tests()
    }

    fn http() -> Arc<serenity::http::Http> {
        Arc::new(serenity::http::Http::new("guarded-terminal-test"))
    }

    fn recovered(episode_generation: u64) -> TurnViewTerminalExpect {
        TurnViewTerminalExpect {
            episode_generation,
            captured: None,
        }
    }

    async fn start(shared: &Arc<SharedData>, message: u64, generation: u64) {
        let (channel_id, message_id, _) = ids(message);
        assert!(
            note_intake_turn_started(shared, &http(), channel_id, message_id, generation, "test")
                .await
        );
    }

    /// The expectation the settlement's fast path records: the episode and the captured pending owner.
    async fn captured(
        shared: &Arc<SharedData>,
        message: u64,
        episode_generation: u64,
    ) -> TurnViewTerminalExpect {
        let (channel_id, message_id, _) = ids(message);
        let captured = capture_intake_pending(shared, channel_id, message_id, "test").await;
        assert!(captured.is_some(), "a started turn has a pending owner");
        TurnViewTerminalExpect {
            episode_generation,
            captured,
        }
    }

    async fn settle(
        shared: &Arc<SharedData>,
        message: u64,
        expect: TurnViewTerminalExpect,
        mark: TurnViewTerminalMark,
    ) -> TurnViewTerminalOutcome {
        let (channel_id, message_id, _) = ids(message);
        note_intake_turn_terminal_if_pending(shared, channel_id, message_id, expect, mark, "test")
            .await
    }

    async fn done(
        shared: &Arc<SharedData>,
        message: u64,
        expect: TurnViewTerminalExpect,
    ) -> TurnViewTerminalOutcome {
        settle(shared, message, expect, TurnViewTerminalMark::Completed).await
    }

    fn calls(shared: &Arc<SharedData>, message: u64) -> usize {
        let target = ids(message).2;
        let ops = shared.turn_view_reconciler.ops();
        ops.iter().filter(|op| op.target == target).count()
    }

    /// The reactions left on the message after every process's calls, oldest process first.
    fn reactions(processes: &[&Arc<SharedData>], message: u64) -> Vec<char> {
        let target = ids(message).2;
        let mut left = Vec::new();
        for shared in processes {
            for op in shared.turn_view_reconciler.ops() {
                if op.target != target {
                    continue;
                }
                left.retain(|emoji| *emoji != op.emoji);
                if op.add {
                    left.push(op.emoji);
                }
            }
        }
        left
    }

    fn pending_record(shared: &SharedData, message: u64, generation: u64) -> PersistedTargetState {
        let (channel_id, message_id, target) = ids(message);
        let mut record = persisted_record(shared, target, shared.provider.as_str(), "pending");
        record.owner_generation = generation;
        record.owner_turn_id = format!("discord:{}:{}", channel_id.get(), message_id.get());
        record
    }

    #[tokio::test]
    async fn guarded_terminal_marks_the_pending_execution_once() {
        let _root = scoped_runtime_root();
        let shared = process();
        start(&shared, 901, 7).await;
        start(&shared, 902, 7).await;

        let expect = captured(&shared, 901, 7).await;
        assert_eq!(
            done(&shared, 901, expect).await,
            TurnViewTerminalOutcome::Applied
        );
        assert_eq!(
            settle(&shared, 902, recovered(7), TurnViewTerminalMark::Failed).await,
            TurnViewTerminalOutcome::Applied
        );

        assert_eq!(reactions(&[&shared], 901), vec!['✅']);
        assert_eq!(reactions(&[&shared], 902), vec!['⚠']);
        assert!(!persisted_exists(ids(901).2));
        let after_first = calls(&shared, 901);
        assert_eq!(
            done(&shared, 901, expect).await,
            TurnViewTerminalOutcome::Absent
        );
        assert_eq!(calls(&shared, 901), after_first);
    }

    #[tokio::test]
    async fn guarded_terminal_never_reattaches_a_mark() {
        let _root = scoped_runtime_root();
        let shared = process();

        assert_eq!(
            done(&shared, 911, recovered(7)).await,
            TurnViewTerminalOutcome::Absent
        );
        assert_eq!(calls(&shared, 911), 0);

        // Someone else cleared the hourglass: the watchdog or the intake sweep.
        start(&shared, 912, 7).await;
        let expect = captured(&shared, 912, 7).await;
        let (channel_id, message_id, _) = ids(912);
        assert!(
            note_intake_turn_cleared(&shared, &http(), channel_id, message_id, 7, "test").await
        );
        let after_clear = calls(&shared, 912);
        assert_eq!(
            done(&shared, 912, expect).await,
            TurnViewTerminalOutcome::Absent
        );
        assert_eq!(calls(&shared, 912), after_clear);
        assert!(reactions(&[&shared], 912).is_empty());

        // A terminal record another path left behind is finished without a request.
        let mut record = pending_record(&shared, 913, 7);
        record.applied = "stopped".to_string();
        write_persisted(&record, ids(913).2);
        assert_eq!(
            done(&shared, 913, recovered(7)).await,
            TurnViewTerminalOutcome::AlreadyTerminal
        );
        assert_eq!(calls(&shared, 913), 0);
        assert!(!persisted_exists(ids(913).2));
    }

    #[tokio::test]
    async fn guarded_terminal_refuses_another_execution_of_the_message() {
        let _root = scoped_runtime_root();
        let shared = process();
        let foreign = TurnViewTerminalOutcome::ForeignAttempt;

        // Still queued: nothing ran for this target yet.
        let (channel_id, message_id, _) = ids(921);
        assert!(
            queue_marker::note_added_queued_generation(
                &shared,
                &http(),
                channel_id,
                message_id,
                '📬',
                7,
                "test"
            )
            .await
        );
        assert_eq!(done(&shared, 921, recovered(7)).await, foreign);
        assert_eq!(reactions(&[&shared], 921), vec!['📬']);

        // Episode A of generation 7 never completes generation 8's pending B.
        start(&shared, 922, 8).await;
        assert_eq!(done(&shared, 922, recovered(7)).await, foreign);

        // A captured owner generation is exact, even when the generation bound would pass.
        let mut older = captured(&shared, 922, 9).await;
        older.captured = older.captured.map(|mut captured| {
            captured.owner_generation = 7;
            captured
        });
        assert_eq!(done(&shared, 922, older).await, foreign);

        // The same owner started again: the earlier start attempt's work is stale.
        start(&shared, 923, 7).await;
        let first_attempt = captured(&shared, 923, 7).await;
        start(&shared, 923, 7).await;
        assert_eq!(done(&shared, 923, first_attempt).await, foreign);

        for message in [922, 923] {
            assert_eq!(reactions(&[&shared], message), vec!['⏳']);
            assert_eq!(calls(&shared, message), 1);
            assert_eq!(persisted_applied(ids(message).2), TurnViewState::Pending);
        }
        let own = captured(&shared, 923, 7).await;
        assert_eq!(
            done(&shared, 923, own).await,
            TurnViewTerminalOutcome::Applied
        );
        assert_eq!(reactions(&[&shared], 923), vec!['✅']);
    }

    #[tokio::test]
    async fn guarded_terminal_completes_a_head_promoted_across_a_restart() {
        let _root = scoped_runtime_root();
        let before = process();
        let (channel_id, _, _) = ids(931);
        let heads = [ids(931).1, ids(932).1];
        for head in heads {
            assert!(
                queue_marker::note_added_queued_generation(
                    &before,
                    &http(),
                    channel_id,
                    head,
                    '📬',
                    7,
                    "test"
                )
                .await
            );
        }

        // Generation 8 dispatches the heads queued at 7; their native episodes carry 8.
        let after = process();
        for head in heads {
            let queued = [SourceMessageQueuedGeneration::new(head, 7)];
            queue_marker::drain_dispatched_queue_markers(
                &after,
                &http(),
                channel_id,
                head,
                &queued,
            )
            .await;
        }
        assert_eq!(
            done(&after, 931, recovered(8)).await,
            TurnViewTerminalOutcome::Applied
        );
        let expect = captured(&after, 932, 8).await;
        assert_eq!(
            done(&after, 932, expect).await,
            TurnViewTerminalOutcome::Applied
        );

        for message in [931, 932] {
            assert_eq!(reactions(&[&before, &after], message), vec!['✅']);
            assert!(!persisted_exists(ids(message).2));
        }
    }

    #[tokio::test]
    async fn guarded_terminal_waits_for_a_readable_pending_record() {
        let _root = scoped_runtime_root();
        let shared = process();
        let target = ids(941).2;
        let path = persisted_path(target);
        std::fs::create_dir_all(path.parent().expect("target directory"))
            .expect("target directory");
        std::fs::write(&path, "{ not a record").expect("write unreadable record");

        assert_eq!(
            done(&shared, 941, recovered(7)).await,
            TurnViewTerminalOutcome::RetryableFailure
        );
        assert_eq!(calls(&shared, 941), 0);
        assert!(path.exists(), "the guarded read never deletes a record");

        write_persisted(&pending_record(&shared, 941, 7), target);
        assert_eq!(
            done(&shared, 941, recovered(7)).await,
            TurnViewTerminalOutcome::Applied
        );
        assert_eq!(reactions(&[&shared], 941), vec!['✅']);
    }

    #[tokio::test]
    async fn guarded_terminal_retries_a_failed_reaction_request() {
        let _root = scoped_runtime_root();
        let shared = process();
        start(&shared, 951, 7).await;
        let expect = captured(&shared, 951, 7).await;
        let fail_next = |deliveries: &[TurnViewDelivery]| {
            let reconciler = &shared.turn_view_reconciler;
            let mut queue = reconciler.test_deliveries.lock().expect("test deliveries");
            queue.extend(deliveries.iter().copied());
        };

        // The hourglass is removed, the mark fails, and the hourglass is put back.
        fail_next(&[TurnViewDelivery::Delivered, TurnViewDelivery::Failed]);
        assert_eq!(
            done(&shared, 951, expect).await,
            TurnViewTerminalOutcome::RetryableFailure
        );
        assert_eq!(captured(&shared, 951, 7).await, expect);
        assert_eq!(persisted_applied(ids(951).2), TurnViewState::Pending);
        assert_eq!(
            done(&shared, 951, expect).await,
            TurnViewTerminalOutcome::Applied
        );
        assert_eq!(reactions(&[&shared], 951), vec!['✅']);

        // A deleted message has nothing left to mark.
        start(&shared, 952, 7).await;
        fail_next(&[TurnViewDelivery::FailedPermanent]);
        assert_eq!(
            done(&shared, 952, recovered(7)).await,
            TurnViewTerminalOutcome::Absent
        );
        assert!(!persisted_exists(ids(952).2));
    }

    #[tokio::test]
    async fn guarded_terminal_converges_to_one_mark_across_crashes() {
        let _root = scoped_runtime_root();
        let first = process();
        start(&first, 961, 7).await;
        let expect = captured(&first, 961, 7).await;

        // The process ends right after the hourglass removal.
        {
            let mut call = Box::pin(done(&first, 961, expect));
            assert!(futures::poll!(call.as_mut()).is_pending());
            assert!(futures::poll!(call.as_mut()).is_pending());
        }
        assert!(reactions(&[&first], 961).is_empty());

        let second = process();
        assert_eq!(
            done(&second, 961, expect).await,
            TurnViewTerminalOutcome::Applied
        );
        assert_eq!(reactions(&[&first, &second], 961), vec!['✅']);

        // The process ends right after the mark, before the pending record is deleted.
        write_persisted(&pending_record(&second, 961, 7), ids(961).2);
        let third = process();
        assert_eq!(
            done(&third, 961, recovered(7)).await,
            TurnViewTerminalOutcome::Applied
        );
        assert_eq!(reactions(&[&first, &second, &third], 961), vec!['✅']);

        for _ in 0..2 {
            let restarted = process();
            assert_eq!(
                done(&restarted, 961, expect).await,
                TurnViewTerminalOutcome::Absent
            );
            assert_eq!(calls(&restarted, 961), 0);
        }
        assert!(!persisted_exists(ids(961).2));
    }

    #[tokio::test]
    async fn guarded_terminal_stays_pending_until_its_record_is_deleted() {
        let _root = scoped_runtime_root();
        let shared = process();
        start(&shared, 971, 7).await;
        let expect = captured(&shared, 971, 7).await;
        let path = persisted_path(ids(971).2);

        // The record cannot be removed: a directory stands in its place.
        std::fs::remove_file(&path).expect("remove pending record");
        std::fs::create_dir(&path).expect("block the record path");
        assert_eq!(
            done(&shared, 971, expect).await,
            TurnViewTerminalOutcome::RetryableFailure
        );
        assert_eq!(captured(&shared, 971, 7).await, expect);

        std::fs::remove_dir(&path).expect("unblock the record path");
        write_persisted(&pending_record(&shared, 971, 7), ids(971).2);
        assert_eq!(
            done(&shared, 971, expect).await,
            TurnViewTerminalOutcome::Applied
        );
        assert_eq!(reactions(&[&shared], 971), vec!['✅']);
        assert!(!path.exists());

        let restarted = process();
        assert_eq!(
            done(&restarted, 971, expect).await,
            TurnViewTerminalOutcome::Absent
        );
        assert_eq!(calls(&restarted, 971), 0);
    }
}

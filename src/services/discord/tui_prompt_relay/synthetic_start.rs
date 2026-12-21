use super::*;
mod admission_fence;
pub(super) mod bridge_handoff;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::discord::inflight::{
        self, synthetic_claim::{preserve_admitted_source, preserve_stamped_source},
    };

    fn synthetic_state(
        channel_id: ChannelId,
        user_msg_id: MessageId,
        tmux_session_name: &str,
        terminal_delivery_committed: bool,
    ) -> InflightTurnState {
        let mut state = InflightTurnState::new(
            ProviderKind::Claude,
            channel_id.get(),
            None,
            5_981_110,
            user_msg_id.get(),
            0,
            "This session is being continued from a previous conversation".to_string(),
            Some("session-4018".to_string()),
            Some(tmux_session_name.to_string()),
            Some("/tmp/agentdesk-4018.jsonl".to_string()),
            None,
            0,
        );
        state.turn_source = TurnSource::ExternalInput;
        state.relay_ownership_only = true;
        state.terminal_delivery_committed = terminal_delivery_committed;
        state.injected_prompt_message_id = Some(user_msg_id.get());
        state
    }

    #[test]
    fn stream_tick_stamp_carries_the_allocation_witness() {
        use inflight::InflightEpisodePin;
        let root = tempfile::tempdir().expect("runtime root");
        let _root = crate::config::set_agentdesk_root_for_test(root.path());

        let channel = ChannelId::new(5_981_101);
        let anchor = MessageId::new(5_981_102);
        let mut admitted = synthetic_state(channel, anchor, "witness-5981", false);
        admitted.relay_ownership_only = false;
        admitted.session_id = None;
        admitted.current_msg_id = 5_981_103;
        admitted.external_turn_id = Some("external-witness-5981".into());
        let actor = Arc::new(CancelToken::new());
        admitted.turn_nonce = actor.turn_nonce().map(str::to_owned);
        inflight::save_inflight_state(&admitted).expect("seed the admitted row");
        assert!(bridge_handoff::record(&admitted, Some(&actor), None));

        let before_pin = InflightEpisodePin::from_state(&admitted);
        let mut baseline = admitted.clone();
        let mut local = admitted.clone();
        local.session_id = Some("native-session-5981".into());
        assert_eq!(
            inflight::save_stream_tick_state_if_bridge_authority(
                &mut baseline,
                &mut local,
                &inflight::InflightTurnIdentity::from_state(&admitted),
                admitted.current_msg_id,
                admitted.current_msg_len,
                "test::5981_stream_tick_witness",
            ),
            inflight::GuardedSaveOutcome::Saved,
        );
        assert_eq!(local.session_id.as_deref(), Some("native-session-5981"));
        assert!(!before_pin.matches_state(&local));
        assert!(
            Arc::ptr_eq(
                &bridge_handoff::retained_actor(&local).unwrap().unwrap(),
                &actor
            ),
            "the witness follows its own episode across the stream-tick stamp"
        );

        let current = InflightEpisodePin::from_state(&local);
        type MutateEpisode = fn(&mut InflightTurnState);
        let successors: [(&str, MutateEpisode); 5] = [
            ("turn_nonce", |row| {
                row.turn_nonce = Some("5981-successor-nonce".into());
            }),
            ("born_generation", |row| row.born_generation += 1),
            ("started_at", |row| {
                row.started_at = "1970-01-01 00:00:01".into();
            }),
            ("user_msg_id", |row| row.user_msg_id += 1),
            ("request_owner_user_id", |row| {
                row.request_owner_user_id += 1
            }),
        ];
        for (axis, mutate) in successors {
            let mut successor = local.clone();
            mutate(&mut successor);
            preserve_stamped_source(&current, &successor);
            assert!(
                bridge_handoff::retained_actor(&successor).is_err(),
                "a successor differing only in {axis} adopted the live witness"
            );
            assert!(
                Arc::ptr_eq(
                    &bridge_handoff::retained_actor(&local).unwrap().unwrap(),
                    &actor
                ),
                "a successor differing only in {axis} displaced the live witness"
            );
        }
    }

    #[test]
    fn stamped_source_witness_refuses_a_foreign_allocation_on_the_same_channel() {
        use inflight::InflightEpisodePin;
        let channel = ChannelId::new(5_984_101);
        let mut first =
            synthetic_state(channel, MessageId::new(5_984_102), "witness-5984-a", false);
        first.relay_ownership_only = false;
        first.current_msg_id = 5_984_103;
        first.external_turn_id = Some("external-witness-5984-a".into());
        let first_actor = Arc::new(CancelToken::new());
        first.turn_nonce = first_actor.turn_nonce().map(str::to_owned);
        assert!(bridge_handoff::record(&first, Some(&first_actor), None));

        let mut second =
            synthetic_state(channel, MessageId::new(5_984_202), "witness-5984-b", false);
        second.relay_ownership_only = false;
        second.current_msg_id = 5_984_203;
        second.born_generation = first.born_generation + 1;
        let second_actor = Arc::new(CancelToken::new());
        second.turn_nonce = second_actor.turn_nonce().map(str::to_owned);
        assert!(!bridge_handoff::record(&second, Some(&second_actor), None));

        let before = InflightEpisodePin::from_state(&second);
        let mut stamped = second.clone();
        stamped.session_id = Some("native-session-5984-b".into());
        assert!(
            before.is_same_episode_as(&InflightEpisodePin::from_state(&stamped)),
            "the second allocation's own tick must reach the witness filter"
        );
        preserve_stamped_source(&before, &stamped);
        assert!(
            bridge_handoff::retained_actor(&stamped).is_err(),
            "the second allocation adopted the first one's surviving actor"
        );
        assert!(Arc::ptr_eq(
            &bridge_handoff::retained_actor(&first).unwrap().unwrap(),
            &first_actor
        ));
    }

    #[test]
    fn admitted_source_witness_advances_only_the_original_allocation() {
        use inflight::InflightEpisodePin;
        let mut before = synthetic_state(
            ChannelId::new(5_071_581),
            MessageId::new(5_071_582),
            "witness-5071",
            false,
        );
        before.relay_ownership_only = false;
        before.session_id = None;
        before.output_path = Some("/var/tmp/witness-5071.jsonl".into());
        before.external_turn_id = Some("external-witness-5071".into());
        let original = Arc::new(CancelToken::new());
        before.turn_nonce = original.turn_nonce().map(str::to_owned);
        let before_pin = InflightEpisodePin::from_state(&before);
        let mut admitted = before.clone();
        admitted.session_id = Some("native-session-5071".into());
        admitted.output_path = Some("/private/var/tmp/witness-5071.jsonl".into());

        preserve_admitted_source(&before_pin, &admitted, &original);
        assert!(bridge_handoff::retained_actor(&admitted).unwrap().is_none());
        assert!(bridge_handoff::record(&before, Some(&original), None));
        preserve_admitted_source(&before_pin, &admitted, &original);
        assert!(Arc::ptr_eq(
            &bridge_handoff::retained_actor(&admitted).unwrap().unwrap(),
            &original
        ));
        assert!(matches!(
            bridge_handoff::original_session_pin(&admitted, Some(&original)),
            Some(None)
        ));

        let successor = Arc::new(CancelToken::from_persisted_turn_nonce(
            before.turn_nonce.clone(),
        ));
        let mut next = admitted.clone();
        next.current_msg_id = 5_071_583;
        preserve_admitted_source(
            &InflightEpisodePin::from_state(&admitted),
            &next,
            &successor,
        );
        assert!(Arc::ptr_eq(
            &bridge_handoff::retained_actor(&admitted).unwrap().unwrap(),
            &original
        ));
        preserve_admitted_source(&before_pin, &next, &original);
        assert!(Arc::ptr_eq(
            &bridge_handoff::retained_actor(&admitted).unwrap().unwrap(),
            &original
        ));
        assert!(bridge_handoff::record(&next, Some(&successor), None));
        preserve_admitted_source(
            &InflightEpisodePin::from_state(&next),
            &admitted,
            &original,
        );
        assert!(Arc::ptr_eq(
            &bridge_handoff::retained_actor(&next).unwrap().unwrap(),
            &successor
        ));
    }

}

use super::*;

pub async fn exercise_fresh_idle_with_row(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::Http>,
    row: &InflightTurnState,
    end: u64,
) {
    let observed = crate::services::discord::inflight::o_seed_observation::Guard::new(
        &ProviderKind::Claude,
        row.channel_id,
    );
    exercise_fresh_idle(
        shared,
        http,
        row,
        end,
        "watcher reached fresh idle".to_owned(),
    )
    .await;
    assert_eq!(
        observed
            .snapshot()
            .event_count("fresh_idle_legacy_settlement"),
        1
    );
}

pub async fn exercise_empty_idle(shared: &Arc<SharedData>, row: &InflightTurnState) {
    exercise_fresh_idle(
        shared,
        &Arc::new(serenity::Http::new("")),
        row,
        0,
        String::new(),
    )
    .await;
}

async fn exercise_fresh_idle(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::Http>,
    row: &InflightTurnState,
    mut end: u64,
    body: String,
) {
    let tmux = row.tmux_session_name.clone().unwrap();
    let output = row.output_path.clone().unwrap();
    let channel = serenity::ChannelId::new(row.channel_id);
    advance_watcher_confirmed_end(
        shared,
        &ProviderKind::Claude,
        channel,
        &tmux,
        end,
        "fresh idle fixture",
    );
    let outcome = handle_no_result_exits(
        &NoResultExitContext {
            http,
            shared,
            channel_id: channel,
            watcher_provider: &ProviderKind::Claude,
            tmux_session_name: &tmux,
            output_path: &output,
            paused: &Arc::default(),
            pause_epoch: &Arc::default(),
            cancel: &Arc::default(),
            turn_delivered: &Arc::default(),
            watcher_instance_id: 0,
        },
        NoResultExitLocals {
            found_result: false,
            epoch_snapshot: 0,
            full_response: &body,
            turn_is_external_input_for_session: false,
            finish_mailbox_on_completion: false,
            prompt_too_long_killed: false,
            terminal_delivery_observed: false,
            active_read_state: Some(ActiveReadState {
                last_output_at: tokio::time::Instant::now(),
                tmux_death_observed: false,
                fresh_ready_for_input_idle: true,
            }),
        },
        &mut NoResultExitState {
            current_offset: &mut end,
            all_data: &mut body.clone(),
            all_data_start_offset: &mut 0,
            all_data_fully_mirrored_to_session_relay: &mut false,
            all_data_session_bound_relay_ack: &mut None,
            all_data_first_forwarded_relay_sequence: &mut None,
            last_relayed_offset: &mut None,
            last_observed_generation_mtime_ns: &mut None,
            placeholder_msg_id: &mut None,
            placeholder_from_restored_inflight: &mut false,
            status_panel_msg_id: &mut None,
            last_edit_text: &mut String::new(),
            monitor_auto_turn_claimed: &mut false,
            monitor_auto_turn_finished: &mut false,
            monitor_auto_turn_synthetic_msg_id: &mut None,
            monitor_auto_turn_ledger_generation: &mut None,
            tmux_death: &mut None,
        },
    )
    .await;
    assert_eq!(outcome, NoResultExitOutcome::ContinueWatcherLoop);
}

use super::*;
use crate::services::discord::commands::control::codex_clear_relaunch_tests::{
    assert_case_child, selected_case,
};
use crate::services::discord::krx_session_host_test_host::hosted_termination_rig as hosted;
use crate::services::provider::ProviderKind;
use crate::services::session_host;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Selector {
    Absent,
    Successor,
    AgyProcess,
    OtherExecution,
    OldNonce,
}

pub(crate) fn boot(
    name: &str,
    channel: u64,
    _selector: Selector,
) -> Option<(hosted::P11TerminationRig, tokio::runtime::Runtime)> {
    if !hosted::in_child(name, channel) {
        return None;
    }
    let rig = hosted::P11TerminationRig::boot(channel);
    rig.thread_installer()();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(rig.thread_installer())
        .build()
        .unwrap();
    Some((rig, runtime))
}

pub(crate) async fn bound(
    rig: &hosted::P11TerminationRig,
    channel: u64,
    selector: Selector,
) -> (Fixture, Arc<SharedData>, String, hosted::LiveSwitches) {
    let hash = "discord_6772d0000000a0d3";
    let provider = ProviderKind::Claude;
    let logical = provider.build_tmux_session_name("e07");
    let name = provider.as_str();
    let key = format!("{name}/{hash}/{}:{logical}", hosted::NODE);
    let mut binding = json!({"host":"herdr_core","endpoint":hosted::NODE,"owner":logical,
        "root":session_host::current_tmux_owner_marker(),"execution_nonce":hosted::EXECUTION});
    match selector {
        Selector::AgyProcess => binding["host"] = json!("process"),
        Selector::OldNonce => {
            binding["execution_nonce"] = json!(uuid::Uuid::new_v4().simple().to_string())
        }
        _ => {}
    }
    let fx = Fixture::on_executor(channel, name, Some(binding), hosted::NODE).await;
    let mut shared = discord::make_shared_data_for_tests_with_storage(Some(fx.pool.clone()));
    let data = Arc::get_mut(&mut shared).unwrap();
    data.token_hash = hash.into();
    data.provider = provider.clone();
    let switches = rig
        .bind(&fx.pool, hash, &key, hosted::HostedState::Bound)
        .await;
    sqlx::query("INSERT INTO session_key_aliases(session_key,session_id) SELECT $1,id FROM sessions WHERE session_key=$2")
        .bind(&logical).bind(&key).execute(&fx.pool).await.unwrap();
    (fx, shared, key, switches)
}

fn case(name: &str, channel: u64, interrupted: bool, selector: Selector) {
    let Some((rig, runtime)) = boot(name, channel, selector) else {
        return;
    };
    runtime.block_on(async {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let (fx, shared, key, _switches) = bound(&rig, channel, selector).await;
        let mut row = cleanup::claim(&fx.pool, &fx.row().await).await.unwrap().unwrap();
        if matches!(selector, Selector::AgyProcess | Selector::OldNonce | Selector::OtherExecution) {
            if selector == Selector::OtherExecution {
                rig.core.world().pid = Some(u32::MAX);
            }
            let expected = if selector == Selector::OldNonce {
                Response::IdentityChanged
            } else {
                Response::NeedsOperator
            };
            let response = run(&shared, &row).await;
            assert_eq!(response, expected);
            assert!(cleanup::respond(&fx.pool, &row, response).await.unwrap());
            assert!(rig.writes().is_empty());
            assert_eq!(
                hosted::row(&fx.pool, &key).await,
                Some((hosted::HostedState::Bound, hosted::EXECUTION.into()))
            );
            fx.pool.close().await;
            return;
        }
        if interrupted {
            let operation = row.routing_cleanup.operation;
            let transition = shared.session_transition_locks.lock(ChannelId::new(channel));
            let (sent, stopped)=tokio::sync::oneshot::channel();
            discord::session_termination::probe_after_settlement(Box::new(move || Box::pin(async move {
                assert!(transition.try_lock_owned().is_err());
                sent.send(()).unwrap();std::future::pending::<()>().await;
            })));
            {
                let end=run(&shared,&row);tokio::pin!(end);
                tokio::select! {
                    response=&mut end=>panic!("must stop after retire, before cleanup postlude: {response:?}"),
                    _=stopped=>{},
                }
            }
            assert_eq!(hosted::row(&fx.pool,&key).await.unwrap().0,hosted::HostedState::Retired);
            assert_ne!(fx.row().await.routing_cleanup_state,"ended");
            fx.wake().await;
            row=cleanup::claim(&fx.pool,&fx.row().await).await.unwrap().unwrap();
            rig.fail_next_process_read();
            assert_eq!(run(&shared,&row).await,Response::Retry,"a failed retired read must remain retryable");
            assert!(cleanup::respond(&fx.pool,&row,Response::Retry).await.unwrap());
            fx.wake().await;
            assert!(cleanup::due(&fx.pool,"claude",hosted::NODE).await.unwrap().iter().any(|next|next.id==row.id));
            row=cleanup::claim(&fx.pool,&fx.row().await).await.unwrap().unwrap();
            assert_eq!(row.routing_cleanup.operation, operation);
        }
        if selector != Selector::Absent {
            let shared = shared.clone();
            discord::session_termination::probe_after_settlement(Box::new(move || Box::pin(async move {
                discord::rebind_channel_session(&shared,ChannelId::new(channel),"/tmp","provider-successor").await;
                let mut core=shared.core.lock().await;
                let session=core.sessions.get_mut(&ChannelId::new(channel)).unwrap();
                session.memento_context_loaded=true;session.memento_reflected=true;
            })));
        }
        assert_eq!(run(&shared,&row).await,Response::Ended);
        if selector != Selector::Absent {
            let core=shared.core.lock().await;
            let session=&core.sessions[&ChannelId::new(channel)];
            assert_eq!(session.session_id.as_deref(),Some("provider-successor"),"cleanup must preserve a successor or unproven selector");
            assert!(session.memento_context_loaded && session.memento_reflected);
        }
        let writes=rig.writes();
        let pane=rig.record(&shared.token_hash,&key).location.unwrap().pane_id;
        assert!(writes.iter().all(|(method,actual)|method==hosted::SINGLE_PANE_TERMINATION && actual==&pane),"unexpected write: {writes:?}");
        assert_eq!(writes.len(),1);
        assert!(cleanup::respond(&fx.pool,&row,Response::Ended).await.unwrap());
        assert!(cleanup::advance(&fx.pool,row.id).await.unwrap());
        use crate::services::tui_o::ownership::execution::{self,SessionRef};
        let fresh=execution::read(&fx.pool,"claude",channel,"mac-b").await.unwrap().unwrap();
        assert_eq!(fresh.session_ref,SessionRef::Fresh);
        let delivery=crate::db::intake_outbox::claim_pending_for_target_except(&fx.pool,"mac-b","claude","fresh-proof",&[]).await.unwrap().unwrap();
        assert!(crate::db::intake_outbox::mark_accepted(&fx.pool,delivery.id,"fresh-proof").await.unwrap());
        assert!(crate::db::intake_outbox::mark_spawned(&fx.pool,delivery.id,"fresh-proof").await.unwrap());
        use crate::services::cluster::intake_router_hook::owner_record::output;
        let next=json!({"native":"new target fixture","generation":1});
        output::tests::start_delivery(&fx.pool,delivery.id,("mac-b","fresh-proof","new-incarnation"),&next).await;
        fx.pool.close().await;
    });
}

#[test]
fn owner_cleanup_hosted_postlude_ends_before_fresh_pg() {
    let test = concat!(
        module_path!(),
        "::owner_cleanup_hosted_postlude_ends_before_fresh_pg"
    );
    let cases = [
        (
            "agy_process_receipt_preserves_bound_relay_pg",
            (73369325, false, Selector::AgyProcess),
        ),
        (
            "owner_cleanup_old_nonce_preserves_new_launch_pg",
            (73369301, false, Selector::OldNonce),
        ),
        (
            "owner_cleanup_changed_execution_refuses_close_pg",
            (73369307, false, Selector::OtherExecution),
        ),
        (
            "owner_cleanup_hosted_postlude_ends_before_fresh_pg",
            (73369312, false, Selector::Absent),
        ),
        (
            "owner_cleanup_hosted_retired_restart_finishes_without_second_close_pg",
            (73369313, true, Selector::Absent),
        ),
        (
            "owner_cleanup_hosted_successor_selector_preserved_pg",
            (73369315, false, Selector::Successor),
        ),
    ];
    if let Some((channel, interrupted, selector)) = selected_case(&cases) {
        case(test, channel, interrupted, selector);
        return;
    }
    for (label, (channel, _, _)) in cases {
        let home = tempfile::tempdir().unwrap();
        assert_case_child(
            label,
            &mut hosted::child_command(test, channel, home.path()),
        );
    }
}

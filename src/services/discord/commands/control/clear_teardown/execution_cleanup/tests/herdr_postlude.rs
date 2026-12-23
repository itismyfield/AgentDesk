use super::*;
use crate::services::discord::commands::control::codex_clear_relaunch_tests::{
    assert_case_child, selected_case,
};
use crate::services::discord::krx_session_host_test_host::herdr_termination_rig as herdr;
use crate::services::session_host;

#[derive(Clone, Copy, PartialEq)]
enum Selector {
    Absent,
    Successor,
    Child,
    ParentGone,
    ParentRetired,
}

fn case(name: &str, channel: u64, interrupted: bool, selector: Selector) {
    if !herdr::in_child(name, channel) {
        return;
    }
    let is_child = matches!(
        selector,
        Selector::Child | Selector::ParentGone | Selector::ParentRetired
    );
    let rig = herdr::P11TerminationRig::boot(if is_child { channel + 1 } else { channel });
    rig.thread_installer()();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(rig.thread_installer())
        .build()
        .unwrap();
    runtime.block_on(async {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let hash = "discord_6772d0000000a0d3";
        let logical = "AgentDesk-claude-e07";
        let key = format!("claude/{hash}/{}:{logical}", herdr::NODE);
        let binding = json!({"host":"herdr","endpoint":herdr::NODE,"owner":logical,
            "root":session_host::current_tmux_owner_marker(),"execution_nonce":herdr::EXECUTION});
        let fx = Fixture::on_executor(channel, "claude", Some(binding), herdr::NODE).await;
        let mut shared = discord::make_shared_data_for_tests_with_storage(Some(fx.pool.clone()));
        Arc::get_mut(&mut shared).unwrap().token_hash = hash.into();
        let _switches = rig.bind(&fx.pool, hash, &key, herdr::HostedState::Bound).await;
        if is_child {
            child_clear(&rig, &shared, channel, &key, logical, selector).await;
            fx.pool.close().await;
            return;
        }
        sqlx::query("INSERT INTO session_key_aliases(session_key,session_id) SELECT $1,id FROM sessions WHERE session_key=$2")
            .bind(logical).bind(&key).execute(&fx.pool).await.unwrap();
        let mut row=cleanup::claim(&fx.pool,&fx.row().await).await.unwrap().unwrap();
        if interrupted {
            let (sent, stopped)=tokio::sync::oneshot::channel();
            discord::herdr_terminate::probe_after_settlement(Box::new(move || Box::pin(async move {
                sent.send(()).unwrap();std::future::pending::<()>().await;
            })));
            {
                let end=run(&shared,&row);tokio::pin!(end);
                tokio::select! {
                    response=&mut end=>panic!("must stop after retire, before cleanup postlude: {response:?}"),
                    _=stopped=>{},
                }
            }
            assert_eq!(herdr::row(&fx.pool,&key).await.unwrap().0,herdr::HostedState::Retired);
            assert_ne!(fx.row().await.routing_cleanup_state,"ended");
            fx.wake().await;
            row=cleanup::claim(&fx.pool,&fx.row().await).await.unwrap().unwrap();
            rig.fail_next_process_read();
            assert_eq!(run(&shared,&row).await,Response::Retry,"a failed retired read must remain retryable");
            assert!(cleanup::respond(&fx.pool,&row,Response::Retry).await.unwrap());
            fx.wake().await;
            assert!(cleanup::due(&fx.pool,"claude",herdr::NODE).await.unwrap().iter().any(|next|next.id==row.id));
            row=cleanup::claim(&fx.pool,&fx.row().await).await.unwrap().unwrap();
        }
        if selector != Selector::Absent {
            let shared = shared.clone();
            discord::herdr_terminate::probe_after_settlement(Box::new(move || Box::pin(async move {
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
        let pane=rig.record(hash,&key).location.unwrap().pane_id;
        assert!(writes.iter().all(|(method,actual)|method.ends_with(".close") && actual==&pane),"unexpected write: {writes:?}");
        assert_eq!(writes.len(),1);
        assert!(cleanup::respond(&fx.pool,&row,Response::Ended).await.unwrap());
        assert!(cleanup::advance(&fx.pool,row.id).await.unwrap());
        use crate::services::tui_o::ownership::execution::{self,SessionRef};
        let fresh=execution::read(&fx.pool,"claude",channel,"mac-b",||Ok(false)).await.unwrap().unwrap();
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

async fn child_clear(
    rig: &herdr::P11TerminationRig,
    shared: &Arc<SharedData>,
    channel: u64,
    key: &str,
    logical: &str,
    selector: Selector,
) {
    use super::super::super::{ClearReport, HerdrEnd, end_herdr};
    use crate::services::provider::ProviderKind;
    use session_host::surface_policy::{Relation, force_relation_for_test};

    async fn clear(shared: &Arc<SharedData>, channel: u64, key: &str) -> HerdrEnd {
        let mut report = ClearReport::default();
        let result = end_herdr(
            shared,
            &ProviderKind::Claude,
            (channel, Some(key)),
            &mut None,
            &mut report,
            None,
        )
        .await;
        assert_eq!(report.end_unconfirmed, result == HerdrEnd::Unconfirmed);
        assert_eq!(report.conversation_reset, result == HerdrEnd::Ended);
        result
    }

    let pool = shared.pg_pool.as_ref().unwrap();
    let parent = channel + 1;
    let relation = force_relation_for_test(channel, Relation::Child { parent });
    let hash = &shared.token_hash;
    let parent_key = format!("claude/{hash}/{}:AgentDesk-claude-parent", herdr::NODE);
    let mut child = rig.record_as((hash, key), herdr::HostedState::Bound, "claude");
    child.owner.channel_id = channel.to_string();
    child.source_ref.channel = channel.to_string();
    let pane = child.location.as_ref().unwrap().pane_id.clone();
    sqlx::query("UPDATE sessions SET channel_id=$1, hosted_execution=$2, claude_session_id='child-id' WHERE session_key=$3")
        .bind(channel.to_string()).bind(json!(child)).bind(key).execute(pool).await.unwrap();
    let mut owner = rig.record_as((hash, &parent_key), herdr::HostedState::Bound, "claude");
    if selector == Selector::ParentRetired {
        owner.state = herdr::HostedState::Retired;
    }
    let other = "11111111111111111111111111111111";
    owner.execution_nonce = other.into();
    owner.source_ref.execution_nonce = other.into();
    owner.expected.as_mut().unwrap().binding_nonce = other.into();
    owner.location.as_mut().unwrap().pane_id = "w1-parent".into();
    sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id, hosted_execution, claude_session_id) VALUES ($1,'claude','idle','discord_channel',$2,$3,$4,'parent-id')")
        .bind(&parent_key).bind(hash).bind(parent.to_string()).bind(json!(owner)).execute(pool).await.unwrap();
    rig.show_child_tab(logical, other, true);
    assert_eq!(clear(shared, channel, key).await, HerdrEnd::Unconfirmed);
    rig.show_child_tab(logical, herdr::EXECUTION, true);
    assert_eq!(
        clear(shared, channel, &parent_key).await,
        HerdrEnd::Unconfirmed
    );
    for wrong in ["w1-parent", "w1-sibling"] {
        child.location.as_mut().unwrap().pane_id = wrong.into();
        sqlx::query("UPDATE sessions SET hosted_execution=$1 WHERE session_key=$2")
            .bind(json!(child))
            .bind(key)
            .execute(pool)
            .await
            .unwrap();
        assert_eq!(clear(shared, channel, key).await, HerdrEnd::Unconfirmed);
    }
    assert!(rig.writes().is_empty());
    child.location.as_mut().unwrap().pane_id.clone_from(&pane);
    sqlx::query("UPDATE sessions SET hosted_execution=$1 WHERE session_key=$2")
        .bind(json!(child))
        .bind(key)
        .execute(pool)
        .await
        .unwrap();
    rig.show_child_tab(logical, herdr::EXECUTION, selector == Selector::Child);
    assert_eq!(clear(shared, channel, key).await, HerdrEnd::Ended);
    assert_eq!(
        herdr::row(pool, key).await,
        Some((herdr::HostedState::Retired, herdr::EXECUTION.into()))
    );
    sqlx::query("UPDATE sessions SET claude_session_id='interrupted' WHERE session_key=$1")
        .bind(key)
        .execute(pool)
        .await
        .unwrap();
    child.state = herdr::HostedState::Retired;
    let evidence = child.expected.take();
    sqlx::query("UPDATE sessions SET hosted_execution=$1 WHERE session_key=$2")
        .bind(json!(child))
        .bind(key)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(clear(shared, channel, key).await, HerdrEnd::Unconfirmed);
    child.expected = evidence;
    sqlx::query("UPDATE sessions SET hosted_execution=$1 WHERE session_key=$2")
        .bind(json!(child))
        .bind(key)
        .execute(pool)
        .await
        .unwrap();
    rig.fail_next_process_read();
    assert_eq!(clear(shared, channel, key).await, HerdrEnd::Unconfirmed);
    let selector = |key: &str| {
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT claude_session_id FROM sessions WHERE session_key=$1",
        )
        .bind(key.to_owned())
        .fetch_one(pool)
    };
    assert_eq!(selector(key).await.unwrap().as_deref(), Some("interrupted"));
    let id = ChannelId::new(channel);
    let mut guard = Some(shared.session_transition_locks.acquire(id).await.unwrap());
    let mut resumed = ClearReport::default();
    assert!(
        crate::services::discord::commands::control::herdr_recovery::clear(
            shared,
            &ProviderKind::Claude,
            id,
            &mut guard,
            &mut resumed,
            None,
        )
        .await
    );
    assert!(resumed.conversation_reset && !resumed.end_unconfirmed);
    assert!(selector(key).await.unwrap().is_none());
    assert_eq!(
        selector(&parent_key).await.unwrap().as_deref(),
        Some("parent-id")
    );
    assert_eq!(
        rig.writes(),
        vec![(herdr::SINGLE_PANE_TERMINATION.to_owned(), pane)]
    );
    let missing = format!("claude/{hash}/{}:AgentDesk-claude-missing", herdr::NODE);
    assert_eq!(
        clear(shared, channel, &missing).await,
        HerdrEnd::NoExecution
    );
    drop(relation);
}

#[test]
fn owner_cleanup_herdr_postlude_ends_before_fresh_pg() {
    let test = concat!(
        module_path!(),
        "::owner_cleanup_herdr_postlude_ends_before_fresh_pg"
    );
    let cases = [
        (
            "clear_child_without_parent_pane_pg",
            (73369321, false, Selector::ParentGone),
        ),
        (
            "clear_child_after_parent_retirement_pg",
            (73369323, false, Selector::ParentRetired),
        ),
        (
            "clear_ends_only_the_exact_child_and_resumes_retired_postlude_pg",
            (73369317, false, Selector::Child),
        ),
        (
            "owner_cleanup_herdr_postlude_ends_before_fresh_pg",
            (73369312, false, Selector::Absent),
        ),
        (
            "owner_cleanup_herdr_retired_restart_finishes_without_second_close_pg",
            (73369313, true, Selector::Absent),
        ),
        (
            "owner_cleanup_herdr_successor_selector_preserved_pg",
            (73369315, false, Selector::Successor),
        ),
    ];
    if let Some((channel, interrupted, selector)) = selected_case(&cases) {
        case(test, channel, interrupted, selector);
        return;
    }
    for (label, (channel, _, _)) in cases {
        let home = tempfile::tempdir().unwrap();
        assert_case_child(label, &mut herdr::child_command(test, channel, home.path()));
    }
}

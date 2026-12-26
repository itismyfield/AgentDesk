use super::*;
use crate::services::discord::commands::control::codex_clear_relaunch_tests::{
    assert_case_child, selected_case,
};
use crate::services::discord::krx_session_host_test_host::herdr_termination_rig as herdr;
use crate::services::provider::ProviderKind;
use crate::services::session_host;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Selector {
    Absent,
    Successor,
    Child,
    AgyChild,
    AgyProcess,
    OtherExecution,
    OldNonce,
    ParentGone,
    ParentRetired,
}

pub(crate) fn boot(
    name: &str,
    channel: u64,
    selector: Selector,
) -> Option<(herdr::P11TerminationRig, tokio::runtime::Runtime)> {
    if !herdr::in_child(name, channel) {
        return None;
    }
    let rig = herdr::P11TerminationRig::boot(if selector.is_child() {
        channel + 1
    } else {
        channel
    });
    rig.thread_installer()();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(rig.thread_installer())
        .build()
        .unwrap();
    Some((rig, runtime))
}

pub(crate) async fn bound(
    rig: &herdr::P11TerminationRig,
    channel: u64,
    selector: Selector,
) -> (Fixture, Arc<SharedData>, String, herdr::LiveSwitches) {
    let hash = "discord_6772d0000000a0d3";
    let provider = if matches!(selector, Selector::AgyChild | Selector::AgyProcess) {
        ProviderKind::Antigravity
    } else {
        ProviderKind::Claude
    };
    let logical = provider.build_tmux_session_name("e07");
    let name = provider.as_str();
    let key = format!("{name}/{hash}/{}:{logical}", herdr::NODE);
    let mut binding = json!({"host":"herdr","endpoint":herdr::NODE,"owner":logical,
        "root":session_host::current_tmux_owner_marker(),"execution_nonce":herdr::EXECUTION});
    match selector {
        Selector::AgyProcess => binding["host"] = json!("process"),
        Selector::OldNonce => {
            binding["execution_nonce"] = json!(uuid::Uuid::new_v4().simple().to_string())
        }
        _ => {}
    }
    let fx = Fixture::on_executor(channel, name, Some(binding), herdr::NODE).await;
    let mut shared = discord::make_shared_data_for_tests_with_storage(Some(fx.pool.clone()));
    let data = Arc::get_mut(&mut shared).unwrap();
    data.token_hash = hash.into();
    data.provider = provider.clone();
    let switches = if provider == ProviderKind::Antigravity {
        use session_host::herdr_for_test::pane_probe::test_support::context_for;
        let context = context_for(name, herdr::EXECUTION);
        rig.bind_as(
            &fx.pool,
            (hash, &key),
            herdr::HostedState::Bound,
            name,
            &context,
        )
        .await
    } else {
        rig.bind(&fx.pool, hash, &key, herdr::HostedState::Bound)
            .await
    };
    if !selector.is_child() {
        sqlx::query("INSERT INTO session_key_aliases(session_key,session_id) SELECT $1,id FROM sessions WHERE session_key=$2")
            .bind(&logical).bind(&key).execute(&fx.pool).await.unwrap();
    }
    (fx, shared, key, switches)
}

impl Selector {
    fn is_child(self) -> bool {
        matches!(
            self,
            Self::Child | Self::AgyChild | Self::ParentGone | Self::ParentRetired
        )
    }
}

fn case(name: &str, channel: u64, interrupted: bool, selector: Selector) {
    let Some((rig, runtime)) = boot(name, channel, selector) else {
        return;
    };
    runtime.block_on(async {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let (fx, shared, key, _switches) = bound(&rig, channel, selector).await;
        if selector.is_child() {
            let logical = key.rsplit_once(':').unwrap().1;
            child_clear(&rig, &shared, channel, &key, logical, selector).await;
            fx.pool.close().await;
            return;
        }
        let mut row = cleanup::claim(&fx.pool, &fx.row().await).await.unwrap().unwrap();
        if matches!(selector, Selector::AgyProcess | Selector::OldNonce | Selector::OtherExecution) {
            if selector == Selector::OtherExecution {
                rig.run_other_execution();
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
                herdr::row(&fx.pool, &key).await,
                Some((herdr::HostedState::Bound, herdr::EXECUTION.into()))
            );
            fx.pool.close().await;
            return;
        }
        if interrupted {
            let operation = row.routing_cleanup.operation;
            let transition = shared.session_transition_locks.lock(ChannelId::new(channel));
            let (sent, stopped)=tokio::sync::oneshot::channel();
            discord::herdr_terminate::probe_after_settlement(Box::new(move || Box::pin(async move {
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
            assert_eq!(row.routing_cleanup.operation, operation);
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
        let pane=rig.record(&shared.token_hash,&key).location.unwrap().pane_id;
        assert!(writes.iter().all(|(method,actual)|method.ends_with(".close") && actual==&pane),"unexpected write: {writes:?}");
        assert_eq!(writes.len(),1);
        assert_eq!(fx.row().await.routing_cleanup_state, "ended");
        let released: bool = sqlx::query_scalar("SELECT hosted_execution IS NULL AND status='disconnected' FROM sessions WHERE session_key=$1").bind(&key).fetch_one(&fx.pool).await.unwrap();
        assert!(released);
        assert!(!cleanup::advance(&fx.pool,row.id).await.unwrap());
        assert_eq!(crate::services::tui_prompt_dedupe::binding_context::observe_spawn_nonce_marker(key.rsplit_once(':').unwrap().1), crate::services::tui_prompt_dedupe::binding_context::SpawnNonceMarker::Absent);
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
    use session_host::surface_policy::{Relation, force_relation_for_test};

    async fn clear(shared: &Arc<SharedData>, channel: u64, key: &str) -> HerdrEnd {
        let mut report = ClearReport::default();
        let result = end_herdr(
            shared,
            &shared.provider,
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
    let provider = shared.provider.as_str();
    let parent_key = format!(
        "{provider}/{hash}/{}:AgentDesk-{provider}-parent",
        herdr::NODE
    );
    let mut child = rig.record_as((hash, key), herdr::HostedState::Bound, provider);
    child.owner.channel_id = channel.to_string();
    child.source_ref.channel = channel.to_string();
    let pane = child.location.as_ref().unwrap().pane_id.clone();
    sqlx::query("UPDATE sessions SET channel_id=$1, hosted_execution=$2, claude_session_id='child-id', raw_provider_session_id='child-id' WHERE session_key=$3")
        .bind(channel.to_string()).bind(json!(child)).bind(key).execute(pool).await.unwrap();
    let mut owner = rig.record_as((hash, &parent_key), herdr::HostedState::Bound, provider);
    if selector == Selector::ParentRetired {
        owner.state = herdr::HostedState::Retired;
    }
    let other = "11111111111111111111111111111111";
    owner.execution_nonce = other.into();
    owner.source_ref.execution_nonce = other.into();
    owner.expected.as_mut().unwrap().binding_nonce = other.into();
    owner.location.as_mut().unwrap().pane_id = "w1-parent".into();
    sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id, hosted_execution, claude_session_id, raw_provider_session_id) VALUES ($1,$5,'idle','discord_channel',$2,$3,$4,'parent-id','parent-id')")
        .bind(&parent_key).bind(hash).bind(parent.to_string()).bind(json!(owner)).bind(provider).execute(pool).await.unwrap();
    rig.show_child_tab(logical, other, true);
    assert_eq!(clear(shared, channel, key).await, HerdrEnd::Unconfirmed);
    rig.show_child_tab(logical, herdr::EXECUTION, true);
    assert_eq!(
        clear(shared, channel, &parent_key).await,
        HerdrEnd::Unconfirmed
    );
    for field in ["parent", "sibling", "token", "endpoint"] {
        let mut wrong = child.clone();
        match field {
            "parent" => wrong.location.as_mut().unwrap().pane_id = "w1-parent".into(),
            "sibling" => wrong.location.as_mut().unwrap().pane_id = "w1-sibling".into(),
            "token" => wrong.owner.discord_token_hash = "other-bot".into(),
            _ => wrong.location.as_mut().unwrap().endpoint_config_key = "other-endpoint".into(),
        }
        sqlx::query("UPDATE sessions SET hosted_execution=$1 WHERE session_key=$2")
            .bind(json!(wrong))
            .bind(key)
            .execute(pool)
            .await
            .unwrap();
        assert_eq!(clear(shared, channel, key).await, HerdrEnd::Unconfirmed);
    }
    assert!(rig.writes().is_empty());
    sqlx::query("UPDATE sessions SET hosted_execution=$1 WHERE session_key=$2")
        .bind(json!(child))
        .bind(key)
        .execute(pool)
        .await
        .unwrap();
    rig.show_child_tab(
        logical,
        herdr::EXECUTION,
        matches!(selector, Selector::Child | Selector::AgyChild),
    );
    if selector == Selector::AgyChild {
        assert!(
            crate::services::discord::herdr_terminate::root_replaced::local(shared, &child)
                .is_err()
        );
    }
    assert_eq!(clear(shared, channel, key).await, HerdrEnd::Ended);
    assert_eq!(
        herdr::row(pool, key).await,
        Some((herdr::HostedState::Retired, herdr::EXECUTION.into()))
    );
    sqlx::query("UPDATE sessions SET claude_session_id='interrupted', raw_provider_session_id='interrupted' WHERE session_key=$1")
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
            "SELECT CASE WHEN provider='antigravity' THEN raw_provider_session_id ELSE claude_session_id END FROM sessions WHERE session_key=$1",
        )
        .bind(key.to_owned())
        .fetch_one(pool)
    };
    assert_eq!(selector(key).await.unwrap().as_deref(), Some("interrupted"));
    let id = ChannelId::new(channel);
    let mut guard = Some(shared.session_transition_locks.acquire(id).await.unwrap());
    let mut resumed = ClearReport::default();
    let recovery = crate::services::discord::commands::control::herdr_recovery::clear(
        shared,
        &shared.provider,
        id,
        &mut guard,
        &mut resumed,
        None,
    )
    .await;
    assert_eq!(recovery, shared.provider == ProviderKind::Claude);
    if recovery {
        assert!(resumed.conversation_reset && !resumed.end_unconfirmed);
    } else {
        drop(guard);
        assert_eq!(clear(shared, channel, key).await, HerdrEnd::Ended);
    }
    assert!(selector(key).await.unwrap().is_none());
    assert_eq!(
        selector(&parent_key).await.unwrap().as_deref(),
        Some("parent-id")
    );
    assert_eq!(
        rig.writes(),
        vec![(herdr::SINGLE_PANE_TERMINATION.to_owned(), pane)]
    );
    let missing = format!(
        "{provider}/{hash}/{}:AgentDesk-{provider}-missing",
        herdr::NODE
    );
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
            "agy_clear_ends_only_its_exact_child_pg",
            (73369324, false, Selector::AgyChild),
        ),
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

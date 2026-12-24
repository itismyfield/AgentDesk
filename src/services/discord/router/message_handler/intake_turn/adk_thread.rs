use super::*;
use crate::services::cluster::attachment_transfer::uploads::PendingUploads;
use crate::services::discord::adk_session;

pub(super) fn resolve_channel_id(
    adk_session_name: Option<&str>,
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
) -> Option<u64> {
    adk_session_name
        .and_then(adk_session::parse_thread_channel_id_from_name)
        .or_else(|| {
            shared
                .dispatch
                .thread_parents
                .contains_key(&channel_id)
                .then_some(channel_id.get())
        })
}

/// Where a turn runs and the routing it owns. Nothing is written until its mailbox claim
/// succeeds, so a turn that has not claimed cannot be taken for the channel's owner.
pub(super) type Route = crate::services::turn_orchestrator::QueuedRoute;

pub(super) async fn turn_binding(
    deps: &IntakeDeps<'_>,
    route: Route,
    parent: Option<&(ChannelId, Option<String>)>,
    (uploads, taken): (&mut PendingUploads, Option<(usize, bool)>),
) -> Option<ResolvedThreadRoleBinding> {
    let shared = deps.shared;
    let channel = route.target;
    let data = shared.core.lock().await;
    let name = data
        .sessions
        .get(&channel)
        .and_then(|s| s.channel_name.clone());
    drop(data);
    let target = || resolve_thread_role_binding(channel, name.as_deref(), parent);
    let Some(role) = route.role else {
        return Some(target());
    };
    let alternate = resolve_role_binding(role, None);
    if crate::services::discord::e2e_control::is_e2e_channel(channel) {
        let pinned = target();
        let compatible = pinned
            .role_binding
            .as_ref()
            .zip(alternate.as_ref())
            .is_some_and(|(a, b)| {
                a.provider == b.provider
                    && a.model == b.model
                    && a.reasoning_effort == b.reasoning_effort
            });
        if !compatible {
            if let Some((count, cleared)) = taken {
                uploads.truncate(count);
                let restore = crate::services::discord::admin_host_guard::return_intake_input;
                restore(shared, channel, (std::mem::take(uploads), Some(cleared))).await;
            }
            let refusal = format!("dispatch role {role} conflicts with E2E channel {channel}");
            tracing::warn!(channel_id = channel.get(), "{refusal}");
            host_refusal::notify(deps.http, shared, (channel, channel), refusal).await;
            return None;
        }
    }
    Some(ResolvedThreadRoleBinding::direct(alternate))
}

/// The thread edge that points at `target` as read at resolve time.
fn parent_of(shared: &SharedData, target: ChannelId) -> Option<ChannelId> {
    (shared.dispatch.thread_parents.iter())
        .filter(|edge| *edge.value() == target)
        .map(|edge| *edge.key())
        .min()
}

/// No routing decision: the channel's override as read at resolve time.
fn inherited_role(shared: &SharedData, target: ChannelId) -> Option<ChannelId> {
    shared.dispatch.role_overrides.get(&target).map(|v| *v)
}

/// Runs right after the claim: this turn's parent edge and override replace the channel's.
/// A replaced parent loses its thread guard, so its queue is kicked like any edge release.
pub(super) fn publish(route: &Route, shared: &Arc<SharedData>, provider: &ProviderKind) {
    let mut replaced = Vec::new();
    shared.dispatch.thread_parents.retain(|parent, thread| {
        let remove = *thread == route.target && Some(*parent) != route.parent;
        if remove {
            replaced.push(*parent);
        }
        !remove
    });
    if let Some(parent) = route.parent {
        shared.dispatch.thread_parents.insert(parent, route.target);
    }
    use crate::services::discord::turn_finalizer::cleanup;
    cleanup::kickoff_thread_parents_after_finalize(shared, provider, replaced);
    match route.role {
        Some(role) => _ = shared.dispatch.role_overrides.insert(route.target, role),
        None => _ = shared.dispatch.role_overrides.remove(&route.target),
    }
}

pub(super) fn resolve(shared: &SharedData, channel_id: ChannelId, queued: Option<Route>) -> Route {
    // A replayed item keeps the route it resolved before it lost its claim.
    match queued {
        Some(queued) if queued.target == channel_id => queued,
        _ => Route {
            target: channel_id,
            parent: parent_of(shared, channel_id),
            role: inherited_role(shared, channel_id),
        },
    }
}

#[cfg(all(test, unix))]
mod route_claim_tests {
    use super::*;
    use crate::services::discord::admin_host_guard::tests::Recorder;
    use crate::test_support::wait::{WAIT_CAP, await_within};

    fn child(test: &str) -> bool {
        let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        crate::services::discord::admin_host_guard::tests::api_child(test)
    }

    async fn runtime(
        channel: ChannelId,
        alternate: ChannelId,
        workspace: &std::path::Path,
        pool: sqlx::PgPool,
    ) -> (Arc<SharedData>, Recorder) {
        let api = await_within(
            Recorder::start_with(Arc::new(move |_, path| {
                path.ends_with(&format!("/channels/{channel}")).then(|| {
                    serde_json::json!({"id":channel.to_string(), "type":0, "name":"route-claim",
                        "guild_id":"1", "position":0, "permission_overwrites":[]})
                })
            })),
            WAIT_CAP,
        )
        .await;
        crate::services::discord::internal_api::init(api.port, None);
        let mut shared =
            crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool));
        let fixture = Arc::get_mut(&mut shared).unwrap();
        fixture.api_port = api.port;
        fixture.provider = ProviderKind::Codex;
        shared.settings.write().await.provider = ProviderKind::Codex;
        crate::services::discord::host_defer_gate::tests::map_channel(&shared, channel, "").await;
        {
            let mut core = shared.core.lock().await;
            let session = core.sessions.get_mut(&channel).unwrap();
            session.channel_name = Some("route-claim".into());
            session.current_path = Some(workspace.display().to_string());
            session.session_id = Some("route-claim-existing".into());
        }
        crate::services::discord::agentdesk_config::write_bindings_for_test(
            &crate::config::runtime_root().unwrap(),
            serde_json::json!([
                {"id":"route-alternate", "name":"Alternate", "provider":"claude",
                    "channels":{"claude":{"id":alternate.to_string(),"model":"haiku","reasoning_effort":"low"}}},
                {"id":"route-pinned", "name":"Pinned", "provider":"codex",
                    "channels":{"codex":{"id":channel.to_string(),"prompt_file":"","model":"gpt-6-luna"}}},
            ]),
        );
        (shared, api)
    }

    mod queue {
        use super::*;
        use crate::services::discord::{
            self,
            queue_io::{input_admission::Admission, input_owner::ingress},
        };

        #[tokio::test]
        async fn e2e_role_conflict_settles_only_its_front_and_restores_original_input_pg() {
            if !child(concat!(
                module_path!(),
                "::e2e_role_conflict_settles_only_its_front_and_restores_original_input_pg"
            )) {
                return;
            }
            let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
            let _mode = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
                "ADK_INTAKE_ROUTING_MODE",
                std::ffi::OsStr::new("disabled"),
            );
            let _generation =
                discord::runtime_store::allocate_and_publish_process_generation_for_tests(true);
            let boot =
                serde_json::from_value(serde_json::json!({"server": {}, "agents": []})).unwrap();
            crate::services::tui_o::channel_policy::install(&boot).unwrap();
            let channel = ChannelId::new(6_342_221);
            let alternate = ChannelId::new(6_342_222);
            let _herdr = discord::health::HerdrReadyChannel::codex(channel.get());
            let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            let (shared, api) = runtime(channel, alternate, root.path(), pool).await;
            let _control = discord::e2e_control::TestControlGuard::set(true, [channel.get()]);
            let _rest = discord::shared_state::test_rest::install(api.http.clone());
            shared
                .http
                .cached_bot_token
                .set("route-fixture".into())
                .unwrap();
            let mailbox = shared.mailbox(channel);
            let persistence =
                discord::queue_persistence_context(&shared, &shared.provider, channel);
            mailbox
                .v2_ensure_channel(&persistence, channel)
                .await
                .unwrap();
            let first = channel.get() + 80;
            let route = Route {
                target: channel,
                parent: None,
                role: Some(alternate),
            };
            for (id, text, uploads) in [
                (
                    first,
                    "retained input with another role",
                    vec!["queued".into()],
                ),
                (first + 1, "/model", Vec::new()),
            ] {
                let mut entry = build_race_requeued_intervention(
                    UserId::new(7),
                    MessageId::new(id),
                    text,
                    false,
                    None,
                    false,
                    false,
                    uploads,
                );
                if id == first {
                    entry = entry.with_route(route);
                }
                let original = ingress::original(&shared.provider, channel, None, &entry).unwrap();
                assert!(matches!(
                    original.admit(&mailbox).await,
                    Admission::Accepted(_)
                ));
            }
            {
                let mut core = shared.core.lock().await;
                let session = core.sessions.get_mut(&channel).unwrap();
                session.pending_uploads = vec!["taken".into()];
                session.cleared = true;
            }
            for expected in [first, first + 1] {
                let front = mailbox
                    .v2_request(|slot| {
                        let owner = slot.as_mut().ok_or("no owner")?;
                        let front = owner.front().ok_or("no front")?;
                        assert!(owner.grant_front(&front)?);
                        Ok(front)
                    })
                    .await
                    .unwrap();
                assert_eq!(front.1.message_id, expected);
                if expected == first {
                    assert_eq!(front.1.pending_uploads, ["queued"]);
                }
                let start = discord::router::message_handler::start_idle_for_test(
                    shared.clone(),
                    channel,
                    front,
                );
                if expected == first {
                    let probe =
                        crate::services::discord::router::intake_dispatch::after_upload_take(
                            channel,
                        )
                        .await;
                    let (taken, resume) = probe.pause();
                    let late = async {
                        await_within(taken, WAIT_CAP).await.unwrap();
                        let mut core = shared.core.lock().await;
                        let session = core.sessions.get_mut(&channel).unwrap();
                        assert!(session.pending_uploads.is_empty());
                        assert!(!session.cleared);
                        session.pending_uploads.push("late".into());
                        resume.send(()).unwrap();
                    };
                    await_within(async { tokio::join!(start, late).0 }, WAIT_CAP)
                        .await
                        .unwrap();
                } else {
                    await_within(start, WAIT_CAP).await.unwrap();
                }
                let core = shared.core.lock().await;
                assert_eq!(core.sessions[&channel].pending_uploads, ["taken", "late"]);
                assert!(core.sessions[&channel].cleared);
                assert!(shared.dispatch.role_overrides.get(&channel).is_none());
            }
            assert!(
                mailbox
                    .v2_request(|slot| Ok(slot.as_ref().unwrap().front().is_none()))
                    .await
                    .unwrap()
            );
            let calls = api.take();
            assert_eq!(
                calls
                    .iter()
                    .filter(|call| call.contains("conflicts with E2E channel"))
                    .count(),
                1
            );
            assert!(
                calls
                    .iter()
                    .any(|call| call.contains("provider 턴을 만들지 않았습니다"))
            );
            shared.mailboxes.remove_fixture_for_test(channel);
        }
    }
}

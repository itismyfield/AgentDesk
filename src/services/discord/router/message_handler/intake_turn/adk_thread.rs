use super::*;
use crate::domain::dispatch_route::session_policy;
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

pub(super) struct RedirectDispatch<'a> {
    pub http: &'a Arc<serenity::http::Http>,
    pub cache: Option<&'a Arc<serenity::cache::Cache>>,
    pub shared: &'a Arc<SharedData>,
    pub provider: &'a ProviderKind,
    pub channel_id: ChannelId,
    pub original_channel_id: ChannelId,
    pub dispatch_id_for_thread: &'a Option<String>,
    pub dispatch_info_cached:
        &'a Option<crate::services::discord::router::thread_binding::DispatchInfo>,
    pub dispatch_type_str: Option<&'a str>,
    pub is_already_thread: bool,
    pub user_text: &'a str,
    pub dispatch_effective_path: &'a str,
    pub pending_uploads: &'a mut PendingUploads,
    pub session_was_cleared: Option<bool>,
    pub queued_drain: bool,
    pub queued: Option<Route>,
}

/// Where a turn runs and the routing it owns. Nothing is written until its mailbox claim
/// succeeds, so a turn that has not claimed cannot be taken for the channel's owner.
pub(super) type Route = crate::services::turn_orchestrator::QueuedRoute;

pub(super) async fn turn_binding(
    deps: &IntakeDeps<'_>,
    route: Route,
    parent: Option<&(ChannelId, Option<String>)>,
    (original, uploads, taken): (ChannelId, &mut PendingUploads, Option<(usize, bool)>),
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
                restore(shared, original, (std::mem::take(uploads), Some(cleared))).await;
            }
            let refusal = format!("dispatch role {role} conflicts with E2E channel {channel}");
            tracing::warn!(channel_id = original.get(), "{refusal}");
            host_refusal::notify(deps.http, shared, (channel, original), refusal).await;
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

pub(super) async fn redirect_dispatch(
    request: RedirectDispatch<'_>,
) -> Result<Option<(Route, bool)>, Error> {
    let RedirectDispatch {
        http,
        cache,
        shared,
        provider,
        channel_id,
        original_channel_id,
        dispatch_id_for_thread,
        dispatch_info_cached,
        dispatch_type_str,
        is_already_thread,
        user_text,
        dispatch_effective_path,
        pending_uploads,
        session_was_cleared,
        queued_drain,
        queued,
    } = request;
    let mut bootstrapped_fresh_thread_session = false;
    let (mut parent, mut role) = (None, None);
    let channel_id = if let Some(did) = dispatch_id_for_thread {
        if !session_policy::dispatch_type_uses_thread_routing(dispatch_type_str) {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] 📢 Dispatch {did} uses primary-channel routing, skipping thread creation"
            );
            role = inherited_role(shared, channel_id);
            channel_id
        } else {
            // Use cached dispatch metadata for thread reuse and cross-channel role override
            let dispatch_info = dispatch_info_cached;
            let is_counter_model_dispatch =
                crate::domain::dispatch_route::use_counter_model_channel(dispatch_type_str);
            let alt_channel_id = dispatch_info
                .as_ref()
                .and_then(|i| i.discord_channel_alt.as_deref())
                .and_then(|s| s.parse::<u64>().ok())
                .map(ChannelId::new);

            if is_already_thread {
                // Ensure thread is accessible (unarchive if needed) before proceeding
                if !super::super::super::verify_thread_accessible(http, channel_id).await {
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::warn!(
                        "  [{ts}] ⚠ Dispatch {did} thread {channel_id} is not accessible (archived/locked), skipping"
                    );
                    return Ok(None);
                }
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] 🧵 Dispatch {did} arrived in existing thread, skipping thread creation"
                );
                // For review dispatches in reused threads, set role override
                // so this turn uses the counter-model channel's role/model.
                if is_counter_model_dispatch {
                    if let Some(alt_ch) = alt_channel_id {
                        let ts = chrono::Local::now().format("%H:%M:%S");
                        tracing::info!(
                            "  [{ts}] 🔄 Review dispatch in reused thread: overriding role to alt channel {}",
                            alt_ch
                        );
                        role = Some(alt_ch);
                    }
                }
                channel_id
            } else {
                // Check if card already has an active thread via internal API
                let existing_thread = dispatch_info
                    .as_ref()
                    .and_then(|i| i.active_thread_id.clone());
                let reuse_tid = existing_thread.as_ref().and_then(|t| {
                    let id = t.parse::<u64>().unwrap_or(0);
                    if id != 0 {
                        Some(ChannelId::new(id))
                    } else {
                        None
                    }
                });

                // A reused thread is judged before it is unarchived, bootstrapped or mapped.
                if let Some(tid) = reuse_tid {
                    let input = (std::mem::take(pending_uploads), session_was_cleared);
                    let target = (tid, original_channel_id, queued_drain);
                    let admitted =
                        host_refusal::admitted_uploads(http, shared, provider, target, input);
                    let Some(uploads) = admitted.await? else {
                        return Ok(None);
                    };
                    *pending_uploads = uploads;
                }
                let reused = if let Some(tid) = reuse_tid {
                    if super::super::super::verify_thread_accessible(http, tid).await {
                        let ts = chrono::Local::now().format("%H:%M:%S");
                        tracing::info!(
                            "  [{ts}] 🧵 Reusing existing thread {} for dispatch {}",
                            tid,
                            did
                        );
                        bootstrapped_fresh_thread_session =
                            super::super::super::super::bootstrap_thread_session(
                                shared,
                                tid,
                                dispatch_effective_path,
                                http,
                                cache,
                            )
                            .await;
                        parent = Some(channel_id);
                        // For review dispatches reusing an implementation thread,
                        // override role/model to use the counter-model channel.
                        if is_counter_model_dispatch {
                            if let Some(alt_ch) = alt_channel_id {
                                let ts = chrono::Local::now().format("%H:%M:%S");
                                tracing::info!(
                                    "  [{ts}] 🔄 Review dispatch reusing thread: overriding role to alt channel {}",
                                    alt_ch
                                );
                                role = Some(alt_ch);
                            }
                        }
                        Some(tid)
                    } else {
                        let ts = chrono::Local::now().format("%H:%M:%S");
                        tracing::info!(
                            "  [{ts}] 🧵 Thread {} is locked/inaccessible, creating new for {}",
                            tid,
                            did
                        );
                        None
                    }
                } else {
                    None
                };

                if let Some(tid) = reused {
                    tid
                } else {
                    // No existing usable thread — create new
                    let thread_title = user_text
                        .find(" - ")
                        .map(|idx| &user_text[idx + 3..])
                        .unwrap_or("dispatch")
                        .chars()
                        .take(90)
                        .collect::<String>();

                    match channel_id
                        .create_thread(
                            http,
                            poise::serenity_prelude::builder::CreateThread::new(thread_title)
                                .kind(poise::serenity_prelude::ChannelType::PublicThread)
                                .auto_archive_duration(
                                    poise::serenity_prelude::AutoArchiveDuration::OneDay,
                                ),
                        )
                        .await
                    {
                        Ok(thread) => {
                            // A thread this process just made has run no Legacy turn.
                            crate::services::tui_o::cutover::record_thread_child(&thread, true);
                            let ts = chrono::Local::now().format("%H:%M:%S");
                            tracing::info!(
                                "  [{ts}] 🧵 Created dispatch thread {} for dispatch {}",
                                thread.id,
                                did
                            );
                            bootstrapped_fresh_thread_session =
                                super::super::super::super::bootstrap_thread_session(
                                    shared,
                                    thread.id,
                                    dispatch_effective_path,
                                    http,
                                    cache,
                                )
                                .await;
                            parent = Some(channel_id);
                            super::super::super::link_dispatch_thread(
                                shared.api_port,
                                did,
                                thread.id.get(),
                                channel_id.get(),
                            )
                            .await;
                            thread.id
                        }
                        Err(e) => {
                            let ts = chrono::Local::now().format("%H:%M:%S");
                            tracing::warn!("  [{ts}] ⚠ Failed to create dispatch thread: {e}");
                            role = inherited_role(shared, channel_id);
                            channel_id // fallback to main channel
                        }
                    }
                }
            }
        }
    } else {
        role = inherited_role(shared, channel_id);
        channel_id
    };
    // A replayed item keeps the route it resolved before it lost its claim.
    let route = match queued {
        Some(queued) if queued.target == channel_id => queued,
        _ => Route {
            target: channel_id,
            parent: parent.or_else(|| parent_of(shared, channel_id)),
            role,
        },
    };
    #[cfg(any(test, feature = "test-support"))]
    route_reached(route.target).await;
    Ok(Some((route, bootstrapped_fresh_thread_session)))
}

#[cfg(all(test, unix))]
#[path = "route_claim_tests.rs"]
mod route_claim_tests;

#[cfg(any(test, feature = "test-support"))]
type RouteHold = (
    ChannelId,
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<()>,
);
#[cfg(any(test, feature = "test-support"))]
static ROUTE_HOLD: std::sync::Mutex<Option<RouteHold>> = std::sync::Mutex::new(None);

/// Test seam: holds the next route resolved to `target` before its claim; the first receiver fires
/// there and the route resumes once the returned sender fires.
#[cfg(any(test, feature = "test-support"))]
fn hold_route(
    target: ChannelId,
) -> (
    tokio::sync::oneshot::Receiver<()>,
    tokio::sync::oneshot::Sender<()>,
) {
    let (reached, at) = tokio::sync::oneshot::channel();
    let (release, resume) = tokio::sync::oneshot::channel();
    *ROUTE_HOLD.lock().unwrap() = Some((target, reached, resume));
    (at, release)
}

#[cfg(any(test, feature = "test-support"))]
async fn route_reached(target: ChannelId) {
    let held = {
        let mut hold = ROUTE_HOLD.lock().unwrap();
        match hold.take() {
            Some((at, reached, resume)) if at == target => Some((reached, resume)),
            other => {
                *hold = other;
                None
            }
        }
    };
    if let Some((reached, resume)) = held {
        let _ = reached.send(());
        let _ = resume.await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::FutureExt;

    /// A queued input refused by its reused Herdr thread hands every taken upload to its queue
    /// owner once; the session gets back only its clear flag and keeps an upload that came later.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_refused_queued_redirect_returns_its_uploads_and_clear_flag() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        // Fence gates stay registered for the whole process, so no other test may use these.
        let original = ChannelId::new(7_024_101);
        let reused = ChannelId::new(7_024_102);
        // Without a database the configured thread's row is unreadable, so Herdr refuses it.
        let hosts = [(reused.get(), "mac-mini")];
        let _hosts = crate::config::session_hosts::force_for_test(Some("mac-mini"), &hosts);
        let map = crate::services::discord::host_defer_gate::tests::map_channel;
        map(&shared, original, "redirect-input").await;
        let upload = |record: &str| {
            crate::services::cluster::attachment_transfer::uploads::Upload::Local(record.into())
        };
        let (taken, queued, late) = (upload("taken"), upload("queued"), upload("late"));
        // The intake already took the session's upload and clear flag; another upload arrived since.
        let late_only = vec![late];
        let mut core = shared.core.lock().await;
        core.sessions.get_mut(&original).unwrap().pending_uploads = late_only.clone();
        drop(core);
        let info = crate::services::discord::router::thread_binding::DispatchInfo {
            active_thread_id: Some(reused.to_string()),
            ..Default::default()
        };
        let http = Arc::new(serenity::http::Http::new("Bot input-test-no-network"));
        let mut uploads = vec![taken.clone(), queued.clone()];
        let result = redirect_dispatch(RedirectDispatch {
            http: &http,
            cache: None,
            shared: &shared,
            provider: &shared.provider,
            channel_id: original,
            original_channel_id: original,
            dispatch_id_for_thread: &Some("dispatch-test".into()),
            dispatch_info_cached: &Some(info),
            dispatch_type_str: None,
            is_already_thread: false,
            user_text: "input",
            dispatch_effective_path: "/unreachable",
            pending_uploads: &mut uploads,
            session_was_cleared: Some(true),
            queued_drain: true,
            queued: None,
        })
        .now_or_never()
        .expect("a queued refusal sends no notice");
        type Handoff =
            crate::services::discord::router::intake_dispatch::QueuedTransitionBusyHandoff;
        let handoff = result
            .err()
            .expect("the refusal goes back to the queue owner")
            .downcast::<Handoff>()
            .expect("a busy handoff");
        assert_eq!(
            handoff.owned_uploads,
            vec![taken, queued],
            "each taken upload goes back to the queue once"
        );
        let core = shared.core.lock().await;
        let session = core.sessions.get(&original).unwrap();
        assert!(
            session.cleared,
            "the redirect's clear flag returns to the session"
        );
        assert_eq!(
            session.pending_uploads, late_only,
            "only the later upload stays on the session"
        );
        assert!(!core.sessions.contains_key(&reused), "no thread bootstrap");
        drop(core);
        assert!(!shared.dispatch.thread_parents.contains_key(&original));
    }
}

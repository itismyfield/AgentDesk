use super::first_input::first_record;
use super::*;
use crate::services::session_host::surface_policy::{Relation, relation};
use crate::services::session_host::{self, thread_host};
use crate::services::tui_o::shadow::SourceId;
use crate::services::tui_prompt_dedupe::{
    self as dedupe,
    binding_context::{SpawnNonceMarker, observe_spawn_nonce_marker},
    binding_events::{self as events, CauseSource, Proposal},
};

struct ChildReservation {
    channel: u64,
    nonce: String,
    parent: Result<Option<u64>, String>,
    pool: PgPool,
    owner: HostedOwner,
    endpoint: HerdrLaunchEndpoint,
    runtime: Handle,
    cwd: PathBuf,
}

pub fn of(turn: &HerdrTurn<'_>, nonce: &str) -> Result<Option<Arc<dyn ChildExecution>>, String> {
    let inherited = matches!(relation(turn.channel_id), Relation::Child { .. })
        && !crate::config::session_hosts::has_herdr_endpoint(turn.channel_id);
    let parent =
        execution_context("claude", nonce).map(|context| context.claude_thread_writer_parent());
    if !inherited && !matches!(parent, Ok(Some(_))) {
        return Ok(None);
    }
    Ok(Some(Arc::new(ChildReservation {
        channel: turn.channel_id,
        nonce: nonce.to_owned(),
        parent,
        pool: turn.pool.clone(),
        owner: turn.owner.clone(),
        endpoint: turn.endpoint.clone(),
        cwd: PathBuf::from(turn.working_dir),
        runtime: Handle::try_current().map_err(|e| e.to_string())?,
    })))
}

impl ChildReservation {
    fn parent(&self) -> Result<u64, String> {
        self.parent
            .clone()?
            .ok_or_else(|| "missing fresh child policy".into())
    }
}

impl ChildExecution for ChildReservation {
    fn admit(&self) -> Result<(), String> {
        self.parent().map(drop)
    }

    fn reserve(&self, attached: &Attached) -> Result<(), String> {
        let parent = self.parent()?;
        let nonce = &attached.nonce;
        not_held(nonce)?;
        let HostedLookup::Found(row) = self.runtime.block_on(load(&self.pool, &self.owner)) else {
            return Err("child execution unreadable before input".into());
        };
        let HostedRecord::Known(record) = row.record else {
            return Err("pending child execution missing".into());
        };
        if record.owner != self.owner
            || record.execution_nonce != *nonce
            || record.state != HostedState::Pending
            || physical(&record) != attached.physical
            || record.location.as_ref().is_none_or(|at| {
                at.host != "herdr"
                    || at.execution_node != self.endpoint.execution_node
                    || at.endpoint_config_key != self.endpoint.config_key
                    || at.socket_addr != self.endpoint.socket_addr
                    || at.named_session != self.endpoint.herdr_session
            })
            || record.expected.as_ref().is_none_or(|expected| {
                expected.binding_provider != "claude" || expected.binding_nonce != *nonce
            })
        {
            return Err("pending child execution changed".into());
        }
        let logical = &self.owner.logical_key;
        crate::services::tui_o::cutover::claude_thread::reserve_herdr_child(
            self.channel,
            parent,
            logical,
            || {
                let context = execution_context("claude", nonce)?;
                let home = context.provider_root.as_deref().and_then(Path::parent);
                let native = &attached.session_id;
                if self.owner.provider != "claude"
                    || self.owner.channel_id != self.channel.to_string()
                    || relation(self.channel) != (Relation::Child { parent })
                    || context.channel_id != Some(self.channel)
                    || context.tmux_session != *logical
                    || context.claude_thread_writer_parent() != Some(parent)
                    || context.owner_runtime_root != session_host::current_tmux_owner_marker()
                    || context.expected_native_session_id.as_ref() != Some(native)
                    || claude_transcript_path(&self.cwd, native, home)? != attached.transcript
                    || session_host::execution_closing(nonce)
                    || !matches!(observe_spawn_nonce_marker(logical), SpawnNonceMarker::Known(current) if current == *nonce)
                    || !matches!(dedupe::herdr_listing(logical), Some((current, true)) if current == *nonce)
                {
                    return Err("child source changed before input".into());
                }
                let path = attached
                    .transcript
                    .to_str()
                    .ok_or("non-UTF8 child transcript")?;
                events::record_pending(&Proposal {
                    channel_id: self.channel,
                    provider: "claude",
                    tmux_session: logical,
                    session_id: Some(native),
                    path,
                    replaced: None,
                    cause: CauseSource::Launch,
                    hook: None,
                })
                .map_err(|error| error.to_string())?;
                let log = events::log_path(self.channel)
                    .map_err(|e| e.to_string())?
                    .ok_or("no child binding log")?;
                let records = events::records_strict_at(&log)
                    .map_err(|e| e.to_string())?
                    .map_err(|_| "corrupt child binding log")?;
                if !records.last().is_some_and(|event| {
                    event.channel_id == self.channel
                        && event.provider == "claude"
                        && event.tmux_session == *logical
                        && event.execution_nonce.as_ref() == Some(nonce)
                        && matches!(&event.new, BindingTarget::Pending {
                        payload_session_id, payload_transcript_path: Some(actual),
                    } if payload_session_id == native && actual == path)
                }) {
                    return Err("child pending reservation did not match".into());
                }
                Ok(())
            },
        )
    }

    fn is_child(&self) -> bool {
        matches!(
            thread_host::parent_policy(self.channel),
            thread_host::PolicyHost::Herdr {
                via_parent: Some(_),
                ..
            }
        ) || execution_context("claude", &self.nonce)
            .is_ok_and(|context| context.claude_thread_writer_parent().is_some())
    }

    fn can_bind(&self, source: &SourceId) -> bool {
        !self.is_child()
            || execution_context("claude", &self.nonce).is_ok_and(|context| {
                context.channel_id == Some(self.channel)
                    && context.tmux_session == self.owner.logical_key
                    && context.expected_native_session_id.as_ref() == Some(&source.session_id)
                    && context.claude_thread_writer_parent().is_some()
                    && first_record(
                        &source.path,
                        &source.session_id,
                        Some((source.dev, source.ino)),
                    )
            })
    }

    fn seed(&self) {
        if let Ok(context) = execution_context("claude", &self.nonce)
            && context.channel_id == Some(self.channel)
            && context.tmux_session == self.owner.logical_key
            && let Some(parent) = context.claude_thread_writer_parent()
            && matches!(thread_host::parent_policy(self.channel),
                thread_host::PolicyHost::Herdr { via_parent: Some(current), .. } if current == parent)
            && let Some(route) = thread_host::reattach_route(self.channel)
            && route.endpoint.execution_node == self.endpoint.execution_node
            && route.endpoint.key == self.endpoint.config_key
            && route.endpoint.socket_path == Path::new(&self.endpoint.socket_addr)
            && route.endpoint.herdr_session == self.endpoint.herdr_session
        {
            thread_host::record_reconnected(self.channel, route);
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod regression_tests {
    use super::*;

    pub fn fresh_for_test(
        turn: &HerdrTurn<'_>,
        mut attached: Attached,
    ) -> Result<Attached, String> {
        attached.child = of(turn, &attached.nonce)?;
        Ok(attached)
    }

    pub fn recovered_for_test(turn: &HerdrTurn<'_>, runtime: &Handle) -> Result<Attached, String> {
        struct Recovery;
        impl HerdrTurnPorts for Recovery {
            fn launch_host(&self) -> Option<Arc<dyn HerdrLaunchHost>> {
                None
            }
            fn hook_events(&self) -> broadcast::Receiver<HookEvent> {
                unreachable!()
            }
            fn attach(&self, request: &AttachRequest<'_>) -> Result<bool, String> {
                crate::services::claude_tui::readiness::test_support::pre_source(
                    &request.owner.logical_key,
                    request.transcript,
                );
                Ok(false)
            }
            fn confirm_bound(
                &self,
                _: &HostedOwner,
                _: &HostedExecution,
                _: &HerdrTarget,
            ) -> Result<(), String> {
                unreachable!()
            }
            fn child(
                &self,
                turn: &HerdrTurn<'_>,
                nonce: &str,
            ) -> Result<Option<Arc<dyn ChildExecution>>, String> {
                of(turn, nonce)
            }
            fn owner_port(&self) -> OwnerPort {
                unreachable!()
            }
        }
        let Some(HostedRecord::Known(record)) = turn.row else {
            return Err("no pending row".into());
        };
        first_input::pending_handover(record, |prior| {
            super::super::pending::pending_source(turn, runtime, &Recovery, prior)
        })
        .map(|(attached, _)| attached)
    }

    pub async fn bind_logged_for_test(turn: &HerdrTurn<'_>, nonce: &str) -> bool {
        let Ok(child) = of(turn, nonce) else {
            return false;
        };
        bind_once_logged(turn, nonce, child.as_deref()).await
    }
}

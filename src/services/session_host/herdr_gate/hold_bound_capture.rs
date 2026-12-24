//! Read the foreground list of the stored pane on the same server.
use std::path::Path;

use super::{ForegroundProcesses, HerdrTarget, HostedExecution, Reads, ServerWitness, pane_probe};
use crate::services::{
    agent_protocol::RuntimeHandoffKind,
    claude_tui::activity::{self, Background},
    provider::ProviderKind,
    tui_prompt_dedupe::{binding_context, runtime_binding_for_tmux_session},
    tui_turn_state,
};

enum_labels!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum IdleCleanupRefusal {
        ExecutionNonce => "execution_nonce_mismatch",
        NonceMarker => "nonce_marker_unverified",
        Provider => "provider_unknown",
        Context => "context_unavailable",
        Binding => "binding_unavailable",
        Record => "record_time_unavailable",
        Witness => "witness_unavailable",
        Session => "context_session_mismatch",
        Root => "context_root_mismatch",
        Channel => "context_channel_unverified",
        BeforeLaunch => "record_before_launch",
        TooRecent => "idle_threshold_not_met",
        ForegroundUnknown => "foreground_unverified",
        ForegroundBusy => "foreground_extra_process",
        RuntimeKind => "provider_binding_mismatch",
        ClaudeBackgroundUnknown => "claude_background_unknown",
        ClaudeChildPending => "claude_child_pending",
        RecheckWitness => "witness_recheck_failed",
        RecheckNonce => "nonce_recheck_failed",
        RecheckBinding => "binding_recheck_failed",
        RecheckRecordUnavailable => "record_time_recheck_unavailable",
        RecheckRecordAdvanced => "record_time_recheck_advanced",
        RecheckRecordRegressed => "record_time_recheck_regressed",
    }
    pub fn as_str(self) -> &'static str
);

use IdleCleanupRefusal::*;

fn require(proven: bool, why: IdleCleanupRefusal) -> Result<(), IdleCleanupRefusal> {
    proven.then_some(()).ok_or(why)
}

use crate::services::session_host::{
    IdleCleanupRequest, InteractiveSessionHost, herdr_endpoints, herdr_host::HostedIdleGuard,
};
use crate::services::tui_prompt_dedupe::{
    TuiRuntimeBinding, runtime_binding_for_tmux_session_under_source_authority,
};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

#[derive(PartialEq, Eq)]
struct Evidence {
    context: binding_context::BindingContext,
    binding: TuiRuntimeBinding,
    path: std::path::PathBuf,
    modified: Option<std::time::SystemTime>,
    last: Option<i64>,
    witness: ServerWitness,
}

struct Refusal {
    guard: HostedIdleGuard,
    evidence: Evidence,
    why: IdleCleanupRefusal,
    delay: Duration,
    until: Instant,
}

const MAX_DELAY: Duration = Duration::from_secs(60 * 60);
static REFUSALS: LazyLock<Mutex<HashMap<String, Refusal>>> = LazyLock::new(Default::default);

impl HostedIdleGuard {
    pub async fn retry_deferred(&self) -> bool {
        let session = &self.record.owner.logical_key;
        let previous = {
            let mut refusals = REFUSALS.lock().unwrap();
            let Some(previous) = refusals.get(session) else {
                return false;
            };
            if previous.guard != *self {
                refusals.remove(session);
                return false;
            }
            if Instant::now() >= previous.until {
                return false;
            }
            refusals.remove(session).unwrap()
        };
        tokio::task::spawn_blocking(move || {
            let guard = &previous.guard;
            let record = &guard.record;
            let registry = herdr_endpoints();
            let (Some(target), Some(view)) = (registry.target(record), registry.view(record))
            else {
                return false;
            };
            if view.ended(record, &view.read_execution()) {
                return false;
            }
            let mut evidence = None;
            let result = target.idle_execution(record, Some(guard.minutes()), &mut evidence);
            if result != Err(previous.why)
                || evidence.as_ref() != Some(&previous.evidence)
                || Instant::now() >= previous.until
            {
                return false;
            }
            let key = record.owner.logical_key.clone();
            REFUSALS.lock().unwrap().entry(key).or_insert(previous);
            true
        })
        .await
        .unwrap_or(false)
    }

    pub fn prove_before_close(&self, target: &HerdrTarget) -> Result<(), IdleCleanupRefusal> {
        let mut evidence = None;
        let result = target.idle_execution(&self.record, Some(self.minutes()), &mut evidence);
        let now = Instant::now();
        let mut refusals = REFUSALS.lock().unwrap();
        refusals.retain(|_, last| last.until + MAX_DELAY > now);
        let session = &self.record.owner.logical_key;
        let previous = refusals.remove(session);
        if let (
            Err(why @ (TooRecent | Record | ClaudeBackgroundUnknown | ClaudeChildPending)),
            Some(evidence),
        ) = (result, evidence)
        {
            let delay = previous
                .filter(|last| last.guard == *self && last.evidence == evidence && last.why == why)
                .map_or(Duration::from_secs(10 * 60), |last| {
                    (last.delay * 2).min(MAX_DELAY)
                });
            refusals.insert(
                session.clone(),
                Refusal {
                    guard: self.clone(),
                    evidence,
                    why,
                    delay,
                    until: now + delay,
                },
            );
        }
        result
    }
}

impl HerdrTarget {
    /// A listed foreground tool keeps the execution busy.
    pub fn hold_bound_foreground_idle(&self) -> Option<bool> {
        self.foreground_idle(false)
    }

    fn foreground(&self, witness: &ServerWitness) -> Option<ForegroundProcesses> {
        let pane = &self.0;
        let expected = pane.expected.as_ref()?;
        let reads = Reads {
            external: false,
            transport: pane.transport.as_ref(),
            next_id: &pane.next_id,
            pane: &pane.pane,
        };
        let (processes, answered) = reads.processes();
        let (root, foreground) = processes.ok()?;
        if answered.as_ref() != Ok(witness)
            || root != Some(expected.root.pid)
            || [&expected.root, &expected.provider_process]
                .into_iter()
                .any(|stamp| {
                    pane_probe::recorded_process(pane.os.as_ref(), stamp)
                        != pane_probe::RecordedProcess::ExactAlive
                })
            || pane.os.parent(expected.provider_process.pid) != Ok(expected.root.pid)
        {
            return None;
        }
        Some(foreground)
    }

    pub fn foreground_idle(&self, require_list: bool) -> Option<bool> {
        let expected = self.0.expected.as_ref()?;
        let witness = self.0.transport.server_witness().ok()?;
        let (root, provider) = (expected.root.pid, expected.provider_process.pid);
        match self.foreground(&witness)? {
            ForegroundProcesses::Listed(pids) if pids.contains(&provider) => {
                Some(pids.into_iter().all(|pid| pid == root || pid == provider))
            }
            ForegroundProcesses::Unreported if !require_list => Some(true),
            _ => None,
        }
    }

    pub fn closed_episode_process_idle(&self, record: &HostedExecution) -> bool {
        self.idle_execution(record, None, &mut None).is_ok()
    }

    pub fn idle_cleanup_proven(
        &self,
        record: &HostedExecution,
        minimum_idle_minutes: u64,
    ) -> Result<(), IdleCleanupRefusal> {
        self.idle_execution(record, Some(minimum_idle_minutes), &mut None)
    }

    fn idle_execution(
        &self,
        record: &HostedExecution,
        cleanup_after: Option<u64>,
        evidence: &mut Option<Evidence>,
    ) -> Result<(), IdleCleanupRefusal> {
        let owner = &record.owner;
        let session = &owner.logical_key;
        let nonce = self.execution_nonce();
        let nonce_matches = || {
            matches!(binding_context::observe_spawn_nonce_marker(session),
                binding_context::SpawnNonceMarker::Known(marked) if marked == nonce)
        };
        require(nonce == record.execution_nonce, ExecutionNonce)?;
        require(nonce_matches(), NonceMarker)?;
        let read_binding = || runtime_binding_for_tmux_session(session);
        let (provider, context, binding) = (
            ProviderKind::from_str(&owner.provider),
            binding_context::execution_context(&owner.provider, nonce),
            read_binding(),
        );
        let provider = provider.ok_or(Provider)?;
        let context = context.map_err(|_| Context)?;
        let binding = binding.ok_or(Binding)?;
        let read_pin = || {
            let channel = context
                .channel_id
                .filter(|_| provider == ProviderKind::Claude)?;
            binding_context::current_transcript_pin("claude", session, channel, nonce, |_| None)
                .map(|(_, pin)| pin)
        };
        let pin = read_pin();
        let path = match &pin {
            _ if binding.runtime_kind == RuntimeHandoffKind::CodexTui => {
                Path::new(&binding.output_path)
            }
            Some(pin) => &pin.path,
            None => Path::new(binding.relay_output_path()),
        };
        let latest = || tui_turn_state::latest_provider_record_unix_nanos(&provider, path);
        let last = latest();
        let server = || self.0.transport.server_witness();
        let witness = server().map_err(|_| Witness)?;
        if cleanup_after.is_some() {
            *evidence = Some(Evidence {
                context: context.clone(),
                binding: binding.clone(),
                path: path.to_owned(),
                modified: path.metadata().and_then(|meta| meta.modified()).ok(),
                last,
                witness: witness.clone(),
            });
        }
        let last = last.ok_or(Record)?;
        require(context.tmux_session == *session, Session)?;
        require(context.owner_runtime_root == owner.runtime_root, Root)?;
        let channel = context.channel_id.map(|id| id.to_string());
        require(channel.as_ref() == Some(&owner.channel_id), Channel)?;
        let launched = context.created_at.timestamp_nanos_opt().unwrap_or(i64::MAX);
        require(cleanup_after.is_some() || last >= launched, BeforeLaunch)?;
        let quiet = chrono::Utc::now() - chrono::DateTime::from_timestamp_nanos(last);
        let minutes = i64::try_from(cleanup_after.unwrap_or(0)).unwrap_or(i64::MAX);
        require(quiet.num_minutes() >= minutes, TooRecent)?;
        let hosted = (&provider, binding.runtime_kind);
        let claude = hosted == (&ProviderKind::Claude, RuntimeHandoffKind::ClaudeTui);
        let codex = hosted == (&ProviderKind::Codex, RuntimeHandoffKind::CodexTui);
        match cleanup_after {
            None => {
                let idle = self.foreground_idle(true).ok_or(ForegroundUnknown)?;
                require(idle, ForegroundBusy)?;
                require(claude, RuntimeKind)?;
            }
            Some(_) if claude => match activity::observe(session).background {
                Background::Clear => {}
                Background::Unknown => return Err(ClaudeBackgroundUnknown),
                Background::ChildPending => return Err(ClaudeChildPending),
            },
            Some(_) => require(codex, RuntimeKind)?,
        }
        require(server().as_ref() == Ok(&witness), RecheckWitness)?;
        require(nonce_matches(), RecheckNonce)?;
        if cleanup_after.is_some() {
            let host = herdr_endpoints()
                .host_for_execution(record)
                .ok_or(RecheckWitness)?;
            let proven = host.cleanup_idle(IdleCleanupRequest {
                session_name: session,
                reason: "idle session expiry",
                prove_idle: Box::new(|authority| {
                    (runtime_binding_for_tmux_session_under_source_authority(authority).as_ref()
                        == Some(&binding))
                    .then_some(())
                    .ok_or((RecheckBinding.as_str(), None))
                }),
            });
            require(proven == Ok(true), RecheckBinding)?;
        } else {
            require(read_binding().as_ref() == Some(&binding), RecheckBinding)?;
        }
        require(read_pin() == pin, RecheckBinding)?;
        match latest() {
            Some(observed) if observed == last => Ok(()),
            Some(observed) if observed > last => Err(RecheckRecordAdvanced),
            Some(_) => Err(RecheckRecordRegressed),
            None => Err(RecheckRecordUnavailable),
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::Duration;

    use crate::services::session_host::herdr_registry;
    use crate::services::session_host::herdr_socket_rig_tests::{
        HerdrRig, PROVIDER, codex_turn_event,
    };

    #[test]
    fn an_idle_codex_session_expires_beside_resident_children_and_any_screen() {
        let rig = HerdrRig::start();
        let registry = rig.registry_on_this_thread();
        let idle = rig.idle_codex();
        let target = herdr_registry::registry().target(&idle.row).unwrap();
        drop(registry);
        rig.provider_seen(&idle.context, true);
        rig.foreground(&[PROVIDER, 30]);
        rig.show_text("• Working (1s • esc to interrupt)");
        assert_eq!(target.foreground_idle(true), Some(false));
        assert_eq!(target.idle_cleanup_proven(&idle.row, 360), Ok(()));
    }

    #[test]
    fn a_relaunched_session_expires_on_the_time_since_its_last_record() {
        let rig = HerdrRig::start();
        let _registry = rig.registry_on_this_thread();
        let idle = rig.idle_codex();
        let target = herdr_registry::registry().target(&idle.row).unwrap();
        let before_launch = codex_turn_event("task_complete", idle.ended - Duration::hours(2));
        std::fs::write(&idle.rollout, before_launch).unwrap();
        let reason = |minutes| {
            let proven = target.idle_cleanup_proven(&idle.row, minutes);
            proven.err().map(|why| why.as_str())
        };
        assert_eq!(reason(530), None);
        assert_eq!(reason(550), Some("idle_threshold_not_met"));
    }

    #[test]
    fn a_session_in_use_or_changed_during_the_check_is_never_expired() {
        use crate::services::session_host::session_temp_path;
        use crate::services::tui_prompt_dedupe::{
            register_tmux_runtime_binding, runtime_binding_for_tmux_session,
        };

        let rig = HerdrRig::start();
        let _registry = rig.registry_on_this_thread();
        let idle = rig.idle_codex();
        let target = herdr_registry::registry().target(&idle.row).unwrap();
        let session = idle.row.owner.logical_key.clone();
        let nonce = idle.row.execution_nonce.clone();
        let marker = session_temp_path(&session, "spawn_nonce");
        let ended = std::fs::read_to_string(&idle.rollout).unwrap();
        let binding = runtime_binding_for_tmux_session(&session).unwrap();
        let refused = |minutes, change: Box<dyn Fn() + Send + Sync>| {
            std::fs::write(&idle.rollout, &ended).unwrap();
            std::fs::write(&marker, &nonce).unwrap();
            register_tmux_runtime_binding(&session, binding.clone());
            rig.on_witness(change);
            let proven = target.idle_cleanup_proven(&idle.row, minutes);
            proven.err().map(|why| why.as_str())
        };
        let writes = |path: &std::path::Path, text: String| {
            let path = path.to_owned();
            Box::new(move || std::fs::write(&path, &text).unwrap()) as Box<dyn Fn() + Send + Sync>
        };
        let started = codex_turn_event("task_started", idle.ended + Duration::seconds(1));
        let earlier = codex_turn_event("task_complete", idle.ended - Duration::seconds(5));
        let (removed, moved, other) = (idle.rollout.clone(), session.clone(), {
            let mut other = binding.clone();
            other.output_path = idle.root.path().join("other.jsonl").display().to_string();
            other
        });
        let replaced = "0".repeat(32);
        assert_eq!(
            [
                refused(360, Box::new(|| ())),
                refused(480, Box::new(|| ())),
                refused(360, writes(&idle.rollout, format!("{ended}{started}"))),
                refused(360, writes(&idle.rollout, earlier)),
                refused(360, Box::new(move || drop(std::fs::remove_file(&removed)))),
                refused(360, writes(marker.as_ref(), replaced)),
                refused(
                    360,
                    Box::new(move || register_tmux_runtime_binding(&moved, other.clone())),
                ),
            ],
            [
                None,
                Some("idle_threshold_not_met"),
                Some("record_time_recheck_advanced"),
                Some("record_time_recheck_regressed"),
                Some("record_time_recheck_unavailable"),
                Some("nonce_recheck_failed"),
                Some("binding_recheck_failed"),
            ]
        );
        rig.serve_as(&[7, 8]);
        assert_eq!(
            refused(360, Box::new(|| ())),
            Some("witness_recheck_failed")
        );
    }

    #[test]
    fn expiration_needs_a_reported_idle_process_list() {
        use crate::services::session_host::herdr_socket_rig_tests::{PANE, SHELL};

        let rig = HerdrRig::start();
        let _registry = rig.registry_on_this_thread();
        let idle = rig.idle_codex();
        let target = herdr_registry::registry().target(&idle.row).unwrap();
        assert_eq!(target.foreground_idle(true), Some(true));
        rig.foreground(&[PROVIDER, 30]);
        assert_eq!(target.foreground_idle(true), Some(false));
        rig.foreground(&[SHELL]);
        assert_eq!(target.foreground_idle(true), None);
        rig.answer(
            "pane.process_info",
            serde_json::json!({
                "type": "pane_process_info",
                "process_info": {"pane_id": PANE, "shell_pid": SHELL, "foreground_process_group_id": PROVIDER}
            }),
        );
        assert_eq!(target.foreground_idle(true), None);
        assert_eq!(target.hold_bound_foreground_idle(), Some(true));
    }

    #[test]
    #[ignore = "reads this machine's live ~/.adk/release and Herdr server; run by hand with --nocapture"]
    fn live_idle_audit_table() {
        use std::{path::Path, sync::Arc};

        use super::super::HerdrTarget;
        use crate::config::session_hosts::approval_store::{
            ApprovalStore, FileApprovalStore, Loaded,
        };
        use crate::db::dispatched_sessions::hosted_execution::{
            HostedState,
            test_support::{location, owner, record},
        };
        use crate::services::agent_protocol::RuntimeHandoffKind;
        use crate::services::claude_tui::activity;
        use crate::services::provider::ProviderKind;
        use crate::services::session_host::herdr::{
            contract::{HerdrTransport, labeled_snapshot},
            model::{HerdrCall, HerdrEndpoint, HerdrRequest},
            transport::{HerdrSocketConfig, HerdrSocketTransport},
            wire::LineJsonFraming,
        };
        use crate::services::tui_prompt_dedupe::{
            Instant, TuiRuntimeBinding, binding_context, binding_events,
            with_tmux_entries_for_tests,
        };
        use crate::services::tui_turn_state::latest_provider_record_unix_nanos;

        let release = dirs::home_dir().unwrap().join(".adk/release");
        let _root = crate::config::set_agentdesk_root_for_test(&release);
        let copied = tempfile::tempdir().unwrap();
        let logs = copied.path().join(binding_events::BINDING_EVENTS_DIR);
        std::fs::create_dir(&logs).unwrap();
        let live_logs = release.join(binding_events::BINDING_EVENTS_DIR);
        match std::fs::read_dir(&live_logs) {
            Ok(entries) => {
                for log in entries.flatten().filter(|log| log.path().is_file()) {
                    if let Err(why) = std::fs::copy(log.path(), logs.join(log.file_name())) {
                        println!("{} not read: {why}", log.path().display());
                    }
                }
            }
            Err(why) => println!("{} not read: {why}", live_logs.display()),
        }
        binding_events::set_test_root(Some(copied.path()));
        let approved = FileApprovalStore::runtime().load();
        let boot = match approved {
            Loaded::Known(boot, _) => boot,
            Loaded::Missing => {
                println!("nothing audited: no approved Herdr endpoint in {release:?}");
                return;
            }
            Loaded::Unavailable(why) => {
                println!("nothing audited: {why} in {release:?}");
                return;
            }
        };
        let Some(node) = boot.local_node() else {
            println!("nothing audited: {release:?} names no local node");
            return;
        };
        let mut config = crate::config::Config::default();
        config.cluster.instance_id = Some(node.to_owned());
        crate::config_live_reload::install(config);
        let herdr = &boot.config().herdr;
        let minutes = herdr.idle_workspace_minutes.unwrap_or(360);

        let mut verdicts = Vec::new();
        println!("session | provider | idle_minutes | claude_background | idle_cleanup({minutes})");
        for (key, configured) in &herdr.endpoints {
            if configured.execution_node.trim() != node {
                continue;
            }
            let socket: &Path = &configured.socket_path;
            let endpoint =
                HerdrEndpoint::new(node, key, socket, &configured.herdr_session).unwrap();
            let config = HerdrSocketConfig::default();
            let transport = Arc::new(HerdrSocketTransport::new(
                &endpoint,
                config,
                LineJsonFraming,
            ));
            let call = HerdrCall {
                id: "idle-audit".into(),
                request: HerdrRequest::SessionSnapshot {},
            };
            let snapshot = match labeled_snapshot(&call, transport.call(&call).0) {
                Ok(snapshot) => snapshot,
                Err(why) => {
                    println!("{key} | - | - | - | no snapshot: {why}");
                    continue;
                }
            };
            let tabs = snapshot.checked_tabs().unwrap_or_else(|why| {
                println!("{key} | - | - | - | child tabs not listed: {why}");
                &[]
            });
            let marked = |label: &str| label.rsplit_once('#').map(|(_, nonce)| nonce.to_owned());
            let workspaces = snapshot.workspaces.iter().flatten().map(|workspace| {
                let token = workspace.launch_token().map(str::to_owned);
                (&workspace.label, token.or_else(|| marked(&workspace.label)))
            });
            let children = tabs.iter().filter_map(|tab| {
                let nonce = marked(&tab.label)?;
                Some((&tab.label, Some(nonce)))
            });
            let mut listed = std::collections::HashSet::new();
            for (label, nonce) in workspaces.chain(children) {
                let launch = nonce.as_deref().and_then(|nonce| {
                    ["claude", "codex"].into_iter().find_map(|provider| {
                        let context = binding_context::execution_context(provider, nonce).ok()?;
                        Some((nonce, context))
                    })
                });
                let Some((nonce, context)) = launch else {
                    println!("{label} | - | - | - | not a Claude or Codex launch");
                    continue;
                };
                if !listed.insert(nonce.to_owned()) {
                    continue;
                }
                let (session, channel) = (&context.tmux_session, context.channel_id.unwrap_or(0));
                let provider = ProviderKind::from_str(&context.provider).unwrap();
                let claude = provider == ProviderKind::Claude;
                let pin = binding_context::current_transcript_pin(
                    &context.provider,
                    session,
                    channel,
                    nonce,
                    |context| {
                        let fold = binding_events::codex::read_ownership(context).ok()?;
                        (!fold.conflicted && fold.pending.is_empty())
                            .then_some(fold.verified?.source)
                    },
                )
                .map(|(_, pin)| pin);
                if let Some(pin) = &pin {
                    let binding = TuiRuntimeBinding {
                        runtime_kind: match claude {
                            true => RuntimeHandoffKind::ClaudeTui,
                            false => RuntimeHandoffKind::CodexTui,
                        },
                        output_path: pin.path.display().to_string(),
                        relay_output_path: None,
                        input_fifo_path: None,
                        session_id: Some(pin.session_id.clone()),
                        last_offset: 0,
                        relay_last_offset: None,
                    };
                    with_tmux_entries_for_tests(session, |entry, _| {
                        *entry = Some((binding, Instant::now()));
                    });
                }
                let quiet = pin
                    .as_ref()
                    .and_then(|pin| latest_provider_record_unix_nanos(&provider, &pin.path))
                    .map_or("unknown".to_owned(), |last| {
                        let last = chrono::DateTime::from_timestamp_nanos(last);
                        (chrono::Utc::now() - last).num_minutes().to_string()
                    });
                let background = if claude {
                    let seen = (0..64).map(|_| activity::observe(session).background);
                    let read = seen
                        .into_iter()
                        .find(|background| *background != activity::Background::Unknown);
                    format!("{:?}", read.unwrap_or(activity::Background::Unknown))
                } else {
                    "-".to_owned()
                };
                let mut owner = owner(&channel.to_string());
                owner.provider = context.provider.clone();
                owner.logical_key = session.clone();
                owner.owner_node = node.to_owned();
                owner.runtime_root = context.owner_runtime_root.clone();
                let mut row = record(&owner, nonce, HostedState::Bound);
                let mut place = location("read-only-audit");
                place.execution_node = node.to_owned();
                place.endpoint_config_key = key.clone();
                place.socket_addr = socket.display().to_string();
                place.named_session = configured.herdr_session.clone();
                row.location = Some(place);
                let target = HerdrTarget::from_location(
                    endpoint.clone(),
                    transport.clone(),
                    &row,
                    Ok(Default::default()),
                )
                .unwrap();
                let proven = target.idle_cleanup_proven(&row, minutes);
                let verdict = proven.err().map_or("OK", |why| why.as_str());
                println!(
                    "{session} | {} | {quiet} | {background} | {verdict}",
                    context.provider
                );
                verdicts.push(verdict);
            }
        }
        println!("audited {} sessions", verdicts.len());
        assert!(
            verdicts.is_empty() || verdicts.iter().any(|why| *why != "nonce_marker_unverified"),
            "no live session matched its launch marker; run with the same HOSTNAME as the dcserver"
        );
    }
}

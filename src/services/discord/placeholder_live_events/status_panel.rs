use crate::services::agent_protocol::{StatusEvent, StatusTodoItem, SubagentSummary};
use crate::services::provider::ProviderKind;

use super::common::{
    STATUS_PANEL_MAX_CHARS, STATUS_PANEL_SUBAGENT_LIMIT, STATUS_PANEL_TODO_LIMIT,
    STATUS_PANEL_WORKFLOW_LIMIT, escape_status_panel_markdown, normalize_summary, truncate_chars,
};
use super::context_panel::{ContextPanelSnapshot, render_context_panel_line};
use super::session_banner_claim::SessionBannerClaims;
use super::session_panel::SessionPanelSnapshot;
use super::status_events::{is_schedule_wakeup_tool, parse_eta_secs};
use super::subagent_panel::{
    SubagentKeyTombstones, clean_match_key, log_idless_terminal_fallback,
    match_subagent_end_fallback, render_live_subagents_section,
};
use super::task_panel::{
    STUCK_BACKGROUND_TASK_TTL, TaskPanelSnapshot, TaskToolSlot, finish_background_task_tool_slot,
    force_abort_stuck_background_task_slots, render_live_tasks_section, render_task_panel_line,
    take_slot_ordinal, task_tool_slot_is_unfinished_background, upsert_background_task_tool_slot,
    upsert_task_tool_slot,
};
use super::workflow_panel::{
    WorkflowAgentSlot, WorkflowSlot, apply_workflow_end, render_workflow_slot, trim_workflow_slot,
    trim_workflows, upsert_workflow_agent, upsert_workflow_phase, workflow_status_label,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SubagentSlot {
    // #4367: read by the extracted `subagent_panel::render_subagent_slot`.
    pub(super) subagent_type: String,
    pub(super) desc: String,
    // #4367: read by the extracted `subagent_panel::render_subagent_slot`.
    pub(super) recent: Option<String>,
    pub(super) finished: Option<bool>,
    /// #3084: Task tool-use id that opened this slot, so `SubagentEnd` closes the
    /// exact slot among parallels instead of the first unfinished one.
    pub(super) tool_use_id: Option<String>,
    // #4177/#4396: read by `subagent_panel::match_subagent_end_fallback`.
    pub(super) agent_id: Option<String>,
    /// #3086: TUI-parity accounting from the finishing `SubagentEnd`; drives the
    /// `Done (N tools · M tokens · Xs)` summary on the render line.
    // #4367: read by the extracted `subagent_panel::render_subagent_slot`.
    pub(super) summary: Option<SubagentSummary>,
    /// `true` when launched with `run_in_background`: an ack-only `SubagentEnd`
    /// leaves it running; terminal events and timeout reconciliation may finalize it.
    background: bool,
    /// #3391: value from the shared saturating slot counter (mirrors
    /// `TaskToolSlot::ordinal`) used for id-less subagent eviction identity.
    // #4396: read by `subagent_panel::log_idless_terminal_fallback`.
    pub(super) ordinal: u64,
    /// #4177: monotonic creation instant, refreshed on observed slot activity
    /// (#4396 — so the TTL measures SILENCE, not lifetime). The stuck-slot sweep
    /// (turn boundary + periodic render tick) force-aborts a background subagent
    /// silent longer than `STUCK_BACKGROUND_TASK_TTL`.
    pub(super) started_at: std::time::Instant,
}
mod completed_kind;
pub mod derived_status;
pub(super) use completed_kind::CompletedKind;
pub(super) use derived_status::DerivedStatus;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LastToolCall {
    pub(super) name: String,
    pub(super) summary: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatusPanelState {
    pub(super) status: DerivedStatus,
    pub(super) last_tool: Option<LastToolCall>,
    pub(super) tool_activity: super::tool_activity::ToolActivityRing,
    pub(super) tool_activity_display: crate::config::ToolActivityDisplay,
    tool_cwd: Option<String>,
    pub(super) session: Option<SessionPanelSnapshot>,
    pub(super) task: Option<TaskPanelSnapshot>,
    pub(super) context: Option<ContextPanelSnapshot>,
    todos: Vec<StatusTodoItem>,
    pub(super) tasks: Vec<TaskToolSlot>,
    pub(super) subagents: Vec<SubagentSlot>,
    // #4396 r3: ownership-conflict tombstones for subagent slots that LEFT this
    // state (footer eviction / trim / resets) — consulted by the fallback
    // matcher, carried across the turn reset. See `SubagentKeyTombstones`.
    pub(super) recently_evicted_subagent_keys: SubagentKeyTombstones,
    pub(super) workflows: Vec<WorkflowSlot>,
    next_slot_ordinal: u64, // #3391: saturating task/subagent ordinal counter.
    // #3477 item 3: instant the turn entered `Completed` (None until then); vs the
    // store's `last_recent_event_at` it gates the late-batch 🖥️ Recent freshness.
    pub(super) completed_at: Option<std::time::Instant>,
    pub(super) background_agent_pending: bool,
    // #3811: intake-set original-request user_msg_id; drives the `요청:` deeplink
    // (`None` for headless/synthetic/id-0 — no real Discord message).
    pub(super) request_user_msg_id: Option<u64>,
    pub(super) request_guild_id: Option<String>,
    // #3983/#4147/#4451: session one-shot + sticky winning-turn prefix ledger.
    // Bookkeeping only; excluded from session snapshot equality.
    session_banner_claims: SessionBannerClaims,
}

impl StatusPanelState {
    /// #3087: on a true session boundary (provider session id delta), clears the
    /// per-session content slots and resets status to `Running`, PRESERVING
    /// context/token usage + session snapshots and the ordinal counter.
    pub(super) fn reset_session_content(&mut self) {
        self.status = DerivedStatus::Running;
        self.last_tool = None;
        self.tool_activity = Default::default();
        self.tool_cwd = None;
        self.todos.clear();
        self.tasks.clear();
        // #4396 r3: the cleared subagents leave the state — tombstone their keys
        // so fallback matching retains the ownership conflict after session reset.
        let now = super::panel_now();
        for slot in &self.subagents {
            self.recently_evicted_subagent_keys
                .push_slot_keys(slot, now);
        }
        self.subagents.clear();
        self.workflows.clear();
        self.completed_at = None; // #3477 item 3: drop the stale freshness gate.
        self.background_agent_pending = false;
        self.request_user_msg_id = None; // #3811: new session = new request context.
        self.request_guild_id = None;
    }

    /// #3983 item4: atomically claim the one-shot session banner for the CURRENT
    /// session snapshot, returning the rendered session line EXACTLY ONCE per
    /// session identity. The identity is the stable `session_instance_key` (the
    /// per-spawn nonce marker), falling back to the provider session id, then the
    /// rendered line itself when neither id is available. A repeat call for the
    /// same identity — the sibling refresh path arriving second, or a later
    /// status tick — returns `None`; a NEW session identity (new spawn / provider
    /// session) makes the stored key stale so the next boundary re-emits. `None`
    /// when there is no session snapshot to banner.
    ///
    /// Callers hold the per-channel `StatusPanelState` mutex across this call, so
    /// the read-current-identity + compare-and-record is a single atomic step:
    /// whichever of the sink/watcher refresh paths reaches it FIRST for a given
    /// session wins the banner, and the other observes the recorded key and skips
    /// (no double emit, no omission).
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn claim_session_banner(&mut self, provider: &ProviderKind) -> Option<String> {
        self.session_banner_claims
            .claim_once(self.session.as_ref(), provider)
    }

    /// #4147: claim the current session banner for the first answer message of
    /// `turn_id`. Unlike the legacy one-shot POST claim, the winning turn gets
    /// the same rendered line on every re-compose so a terminal replace cannot
    /// wipe a banner shown during streaming. A later turn in the same session
    /// gets `None`; a new session identity re-arms the prefix.
    ///
    /// When ordinary turn cleanup has temporarily cleared the session snapshot,
    /// the already-winning turn may still re-compose from its stored line. This
    /// preserves #4451's redrive guarantee without letting a different turn
    /// inherit stale session chrome.
    pub(super) fn claim_session_banner_prefix(
        &mut self,
        provider: &ProviderKind,
        turn_id: &str,
    ) -> Option<String> {
        self.session_banner_claims
            .claim_prefix(self.session.as_ref(), provider, turn_id)
    }

    pub(super) fn reset_turn_content_preserving_unfinished_footer_residuals(&mut self) -> bool {
        // #3473: turn-boundary reconciliation — force a TTL-expired stuck
        // background task to `aborted` BEFORE the retain filter so it is dropped
        // here instead of sitting ⏳ forever.
        let now = super::panel_now();
        force_abort_stuck_background_task_slots(&mut self.tasks, now);
        force_abort_stuck_subagent_slots(&mut self.subagents, now);
        let tasks = self
            .tasks
            .iter()
            .filter(|slot| task_tool_slot_is_unfinished_background(slot))
            .cloned()
            .collect::<Vec<_>>();
        let subagents = self
            .subagents
            .iter()
            .filter(|slot| slot.is_unfinished_background())
            .cloned()
            .collect::<Vec<_>>();
        let has_residuals = !tasks.is_empty() || !subagents.is_empty();
        // #4396 r3: every slot NOT kept as a residual leaves the state here —
        // tombstone the departing keys before the state is rebuilt.
        for slot in self
            .subagents
            .iter()
            .filter(|s| !s.is_unfinished_background())
        {
            self.recently_evicted_subagent_keys
                .push_slot_keys(slot, now);
        }
        *self = StatusPanelState {
            tasks,
            subagents,
            // #4396 r3: the tombstones outlive the slots they guard.
            recently_evicted_subagent_keys: std::mem::take(
                &mut self.recently_evicted_subagent_keys,
            ),
            background_agent_pending: self.background_agent_pending,
            // #3391: carry the ordinal counter across the state rebuild.
            next_slot_ordinal: self.next_slot_ordinal,
            request_user_msg_id: self.request_user_msg_id, // #3811: survive turn reset
            request_guild_id: self.request_guild_id.clone(),
            // #4451: this claim is session-scoped, not turn-scoped. The health
            // redrive path can run ordinary turn cleanup every 30 seconds while
            // the same tmux/provider session remains alive. Dropping the claim
            // here re-posted the same one-shot banner on every redrive.
            session_banner_claims: self.session_banner_claims.clone(),
            ..StatusPanelState::default()
        };
        has_residuals
    }

    /// #4451: a claimed session banner is durable turn bookkeeping. Keep the
    /// channel state entry across ordinary turn cleanup even when it carries no
    /// footer residuals or request anchor, otherwise removing the entry would
    /// discard the preserved claim immediately.
    pub(super) fn has_session_banner_claim(&self) -> bool {
        self.session_banner_claims.has_claim()
    }

    pub(super) fn apply(&mut self, event: StatusEvent) {
        self.tool_activity.apply(&event, self.tool_cwd.as_deref());
        match event {
            StatusEvent::ToolActivity { .. } => {}
            StatusEvent::ToolActivityCwd { cwd } => self.tool_cwd = Some(cwd),
            StatusEvent::ToolStart { name, args_summary } => {
                self.last_tool = Some(LastToolCall {
                    name: name.clone(),
                    summary: args_summary.clone(),
                });
                if is_schedule_wakeup_tool(&name) {
                    self.status =
                        DerivedStatus::ScheduleWakeup(parse_eta_secs(args_summary.as_deref()));
                } else {
                    self.status = DerivedStatus::ToolRunning {
                        name,
                        summary: args_summary,
                    };
                }
            }
            StatusEvent::ToolEnd { success: _ } => {
                self.status = DerivedStatus::Running;
            }
            StatusEvent::SubagentStart {
                subagent_type,
                desc,
                agent_id,
                tool_use_id,
                background,
            } => {
                // #3920: keep "was a real value provided?" BEFORE defaulting, so a
                // background-promotion re-affirmation (an async launch ack carries
                // no desc/type) never overwrites the launching slot's real
                // description with the `subagent`/`Task` placeholders.
                let provided_desc = desc.filter(|value| !value.trim().is_empty());
                let provided_type = subagent_type.filter(|value| !value.trim().is_empty());
                let provided_agent_id = agent_id.filter(|value| !value.trim().is_empty());
                // A background `SubagentStart` re-affirms (and #3920: PROMOTES) the
                // still-running slot for this tool-use id. Matching ANY unfinished
                // slot — not only an already-background one — lets an async/
                // `run_in_background` Agent launch (whose async-ness is known only
                // from the launch-ack `toolUseResult`, not the tool INPUT) flip its
                // foreground-looking slot to a background subagent. That keeps it
                // alive across turn-boundary resets like a Bash `run_in_background`
                // task, instead of being dropped a turn later (#3920).
                if background
                    && let Some(id) = tool_use_id.as_deref().filter(|id| !id.trim().is_empty())
                    && let Some(slot) = self.subagents.iter_mut().rev().find(|slot| {
                        slot.finished.is_none() && slot.tool_use_id.as_deref() == Some(id)
                    })
                {
                    slot.background = true;
                    if let Some(subagent_type) = provided_type {
                        slot.subagent_type = subagent_type;
                    }
                    if let Some(desc) = provided_desc {
                        slot.desc = desc;
                    }
                    if let Some(agent_id) = provided_agent_id {
                        slot.agent_id = Some(agent_id);
                    }
                    let running_desc = slot.desc.clone();
                    self.status = DerivedStatus::SubagentRunning { desc: running_desc };
                    return;
                }
                let desc = provided_desc.unwrap_or_else(|| "subagent".to_string());
                let subagent_type = provided_type.unwrap_or_else(|| "Task".to_string());
                let ordinal = take_slot_ordinal(&mut self.next_slot_ordinal);
                self.subagents.push(SubagentSlot {
                    subagent_type,
                    desc: desc.clone(),
                    recent: None,
                    finished: None,
                    tool_use_id,
                    summary: None,
                    agent_id: provided_agent_id,
                    background,
                    ordinal,
                    started_at: super::panel_now(),
                });
                self.status = DerivedStatus::SubagentRunning { desc };
                trim_subagents(
                    &mut self.subagents,
                    &mut self.recently_evicted_subagent_keys,
                );
            }
            StatusEvent::SubagentEvent { summary } => {
                if let Some(slot) = self
                    .subagents
                    .iter_mut()
                    .rev()
                    .find(|slot| slot.finished.is_none())
                {
                    slot.recent = Some(normalize_summary(&summary));
                    slot.started_at = super::panel_now(); // #4396: alive — reset the TTL clock.
                    self.status = DerivedStatus::SubagentRunning {
                        desc: slot.desc.clone(),
                    };
                }
            }
            StatusEvent::SubagentActivity {
                tool_use_id,
                summary,
            } => self.set_subagent_activity(tool_use_id, summary),
            StatusEvent::SubagentEnd {
                success,
                agent_id,
                desc,
                tool_use_id,
                summary,
                ack_only,
            } => {
                // #3084/#4177: real subagent lifecycle records pair start->finish by
                // exact Task `tool_use_id`; if an id-bearing completion misses, do
                // not guess another unfinished slot.
                let id = tool_use_id.as_deref();
                let matched = id.and_then(|id| {
                    self.subagents.iter().rposition(|slot| {
                        slot.finished.is_none() && slot.tool_use_id.as_deref() == Some(id)
                    })
                });
                // #3086 P1 / #3359: ack-only id-bearing ends are safe only
                // on an exact id match; genuine id-bearing completions may use
                // a unique agent-id/description fallback (#4177).
                let fallback = (!ack_only && id.is_some())
                    .then(|| {
                        match_subagent_end_fallback(
                            &self.subagents,
                            &self.recently_evicted_subagent_keys,
                            agent_id.as_deref(),
                            desc.as_deref(),
                        )
                    })
                    .flatten();
                let target = match matched {
                    Some(index) => Some(index),
                    None if id.is_some() => fallback,
                    None if ack_only => self
                        .subagents
                        .iter()
                        .rposition(|slot| slot.finished.is_none() && slot.tool_use_id.is_none()),
                    // #4396 point 2: an id-less GENUINE end that carries a match
                    // key (async task-notification without `<tool-use-id>`) closes
                    // ONLY a uniquely agent_id/desc-matched slot — zero/ambiguous
                    // matches drop the event (a stale running slot beats
                    // finalizing/evicting the wrong one). Key-LESS id-less ends
                    // below keep the legacy last-unfinished fallback (`system`
                    // stream path / failed id-less launches).
                    None if clean_match_key(agent_id.as_deref()).is_some()
                        || clean_match_key(desc.as_deref()).is_some() =>
                    {
                        let matched = match_subagent_end_fallback(
                            &self.subagents,
                            &self.recently_evicted_subagent_keys,
                            agent_id.as_deref(),
                            desc.as_deref(),
                        );
                        log_idless_terminal_fallback(
                            &self.subagents,
                            matched,
                            agent_id.as_deref(),
                            desc.as_deref(),
                        );
                        matched
                    }
                    None => self
                        .subagents
                        .iter()
                        .rposition(|slot| slot.finished.is_none()),
                };
                let slot = target.map(|index| &mut self.subagents[index]);
                if let Some(slot) = slot {
                    // A background ack-only end is just a launch ack (slot keeps
                    // running); a genuine/foreground end still closes it.
                    let finalize = !(ack_only && slot.background);
                    if finalize {
                        slot.finished = Some(success);
                    }
                    // #3086: attach Done summary only when accounting present.
                    if let Some(summary) = summary.filter(|summary| !summary.is_empty()) {
                        slot.summary = Some(summary);
                    }
                }
                self.status = DerivedStatus::Running;
            }
            StatusEvent::TaskToolUpdate {
                name,
                task_id,
                summary,
                status,
            } => {
                upsert_task_tool_slot(
                    &mut self.tasks,
                    &mut self.next_slot_ordinal,
                    name,
                    task_id,
                    summary,
                    status,
                );
            }
            StatusEvent::BackgroundTaskStart {
                name,
                summary,
                tool_use_id,
            } => {
                upsert_background_task_tool_slot(
                    &mut self.tasks,
                    &mut self.next_slot_ordinal,
                    name,
                    summary,
                    tool_use_id,
                );
            }
            StatusEvent::BackgroundTaskEnd {
                tool_use_id,
                success,
            } => {
                finish_background_task_tool_slot(&mut self.tasks, &tool_use_id, success);
            }
            StatusEvent::TodoUpdate { items } => {
                self.todos = items
                    .into_iter()
                    .filter(|item| !item.content.trim().is_empty())
                    .take(STATUS_PANEL_TODO_LIMIT)
                    .collect();
            }
            StatusEvent::MonitorWait => {
                self.status = DerivedStatus::MonitorWait;
            }
            StatusEvent::ScheduleWakeup { eta_secs } => {
                self.status = DerivedStatus::ScheduleWakeup(eta_secs);
            }
            StatusEvent::WorkflowStart { task_id, name } => {
                let label = {
                    let slot = self.workflow_slot_mut(task_id.clone());
                    if let Some(name) = name.filter(|value| !value.trim().is_empty()) {
                        slot.name = Some(normalize_summary(&name));
                    }
                    trim_workflow_slot(slot);
                    workflow_status_label(slot)
                };
                self.status = DerivedStatus::WorkflowRunning { label };
                trim_workflows(&mut self.workflows);
            }
            StatusEvent::WorkflowPhase {
                task_id,
                index,
                title,
            } => {
                let label = {
                    let slot = self.workflow_slot_mut(task_id);
                    upsert_workflow_phase(&mut slot.phases, index, title);
                    trim_workflow_slot(slot);
                    workflow_status_label(slot)
                };
                self.status = DerivedStatus::WorkflowRunning { label };
                trim_workflows(&mut self.workflows);
            }
            StatusEvent::WorkflowAgent {
                task_id,
                index,
                label,
                phase_index,
                phase_title,
                state,
            } => {
                let label = {
                    let slot = self.workflow_slot_mut(task_id);
                    upsert_workflow_agent(
                        &mut slot.agents,
                        WorkflowAgentSlot {
                            index,
                            label,
                            phase_index,
                            phase_title,
                            state,
                        },
                    );
                    trim_workflow_slot(slot);
                    workflow_status_label(slot)
                };
                self.status = DerivedStatus::WorkflowRunning { label };
                trim_workflows(&mut self.workflows);
            }
            StatusEvent::WorkflowLog { task_id, summary } => {
                {
                    let slot = self.workflow_slot_mut(task_id);
                    let summary = normalize_summary(&summary);
                    if !summary.is_empty() {
                        slot.recent = Some(summary);
                    }
                    trim_workflow_slot(slot);
                }
                trim_workflows(&mut self.workflows);
            }
            StatusEvent::WorkflowEnd {
                task_id,
                success,
                summary,
            } => {
                if apply_workflow_end(&mut self.workflows, task_id, success, summary) {
                    trim_workflows(&mut self.workflows);
                    if matches!(self.status, DerivedStatus::WorkflowRunning { .. }) {
                        self.status = DerivedStatus::Running;
                    }
                }
            }
            StatusEvent::TurnCompleted {
                background,
                background_agent_pending,
            } => {
                self.status = DerivedStatus::Completed {
                    kind: CompletedKind::from_background(background),
                };
                self.background_agent_pending = background_agent_pending;
                self.completed_at = Some(super::panel_now()); // #3477 item 3
            }
            StatusEvent::Heartbeat => {
                if matches!(self.status, DerivedStatus::Running) {
                    self.status = DerivedStatus::Running;
                }
            }
        }
    }

    /// #3204/#3198: routes a running subagent's live step onto its slot's recent
    /// line (UNFINISHED id-matching slot; id-bearing no-match dropped).
    fn set_subagent_activity(&mut self, tool_use_id: Option<String>, summary: String) {
        let id = tool_use_id.as_deref();
        let target = self.subagents.iter_mut().rev().find(|slot| {
            slot.finished.is_none() && (id.is_none() || slot.tool_use_id.as_deref() == id)
        });
        if let Some(slot) = target {
            let summary = normalize_summary(&summary);
            if !summary.trim().is_empty() {
                slot.recent = Some(summary);
            }
            slot.started_at = super::panel_now(); // #4396: alive — reset the TTL clock.
        }
    }

    fn workflow_slot_mut(&mut self, task_id: Option<String>) -> &mut WorkflowSlot {
        let index = task_id
            .as_deref()
            .and_then(|task_id| {
                self.workflows
                    .iter()
                    .position(|slot| slot.task_id.as_deref() == Some(task_id))
            })
            .or_else(|| (task_id.is_none() && self.workflows.len() == 1).then_some(0));
        if let Some(index) = index {
            return &mut self.workflows[index];
        }
        self.workflows.push(WorkflowSlot {
            task_id,
            name: None,
            phases: Vec::new(),
            agents: Vec::new(),
            recent: None,
            finished: None,
        });
        self.workflows.last_mut().expect("workflow just pushed")
    }
}

pub(super) fn render_status_panel(
    snapshot: StatusPanelState,
    provider: &ProviderKind,
    // #4601: precomputed `턴 시작 : …\n마지막 업데이트 : …` time lines.
    time_line: String,
    // #4601: precomputed `턴 트리거:` deeplink, rendered immediately after the
    // activity line (or `None` for headless/synthetic/id-0 turns).
    turn_trigger_line: Option<String>,
) -> String {
    render_status_panel_for(snapshot, provider, time_line, turn_trigger_line, false)
}

/// A class render with titled sections over the 2000-unit limit (or, for `footer`, the footer body
/// budget) is fitted section-wise, because the cuts would otherwise drop trailing sections whole.
pub(super) fn render_status_panel_for(
    snapshot: StatusPanelState,
    provider: &ProviderKind,
    time_line: String,
    turn_trigger_line: Option<String>,
    footer: bool,
) -> String {
    let activity_line = super::freshness::render_panel_activity_line(&snapshot, provider);
    let time_lines = time_line.lines().collect::<Vec<_>>();
    let mut header_lines = std::iter::once(activity_line.as_str())
        .chain(time_lines)
        .collect::<Vec<_>>();
    let trigger = turn_trigger_line.filter(|line| !line.trim().is_empty());
    if let Some(trigger) = trigger.as_deref() {
        header_lines.insert(1, trigger);
    }
    let header_lines =
        crate::services::terminal_status_formatting::format_subtext_lines(header_lines);
    let mut sections = vec![header_lines.join("\n")];

    // #3983 item4: the session line is NO LONGER rendered in the every-tick
    // footer. It is composed once at the top of the first answer message via
    // `session_banner.rs`, so the
    // repeated per-tick footer echo of `🆕 새 세션 시작 · provider session … · tmux …`
    // is retired. Track A's header is unaffected.

    if let Some(task) = snapshot.task.as_ref() {
        sections.push(render_task_panel_line(task));
    }

    if let Some(context_line) = snapshot
        .context
        .as_ref()
        .and_then(|context| render_context_panel_line(context, provider))
    {
        sections.push(context_line);
    }

    if !snapshot.todos.is_empty() {
        let lines = snapshot
            .todos
            .iter()
            .take(STATUS_PANEL_TODO_LIMIT)
            .map(|item| {
                let content = escape_status_panel_markdown(&normalize_summary(&item.content));
                format!(
                    "- {} {}",
                    item.status.checkbox_marker(),
                    truncate_chars(&content, 110)
                )
            })
            .collect::<Vec<_>>();
        sections.push(format!("Plan\n{}", lines.join("\n")));
    }

    // #3983 item 5a: the compact 🖥️ Recent + host block is removed from the footer
    // (the terminal echo is retired from the status panel entirely).
    // #4093: the in-progress-only Tasks section (filter + #3404 compaction +
    // empty-section guard) lives in `task_panel::render_live_tasks_section`.
    if let Some(section) = render_live_tasks_section(&snapshot.tasks) {
        sections.push(section);
    }

    // #4367: the in-progress-only Subagents section (filter + #3404 compaction +
    // empty-section guard) lives in `subagent_panel::render_live_subagents_section`,
    // mirroring #4093's Tasks extraction. The Codex suppression stays here.
    if !matches!(provider, ProviderKind::Codex)
        && let Some(section) = render_live_subagents_section(&snapshot.subagents)
    {
        sections.push(section);
    }

    if !matches!(provider, ProviderKind::Codex) && !snapshot.workflows.is_empty() {
        let lines = snapshot
            .workflows
            .iter()
            .rev()
            .take(STATUS_PANEL_WORKFLOW_LIMIT)
            .flat_map(render_workflow_slot)
            .collect::<Vec<_>>();
        if !lines.is_empty() {
            sections.push(format!("Workflow\n{}", lines.join("\n")));
        }
    }

    if snapshot.tool_activity_display == crate::config::ToolActivityDisplay::Summary
        && !snapshot.tool_activity.is_empty()
        && !snapshot.status.is_terminal()
    {
        super::tool_activity::fit_panel(sections)
    } else {
        // Judge the untruncated panel: the 2000-unit cut below drops trailing sections whole.
        let formatted = sections
            .iter()
            .map(|section| {
                crate::services::terminal_status_formatting::format_subtext_block(section)
            })
            .collect::<Vec<_>>();
        let lossless = join_status_panel_sections(&formatted);
        let body = lossless
            .trim()
            .split_once('\n')
            .map_or("", |(_, body)| body);
        let over_footer_budget = footer
            && body.len()
                > super::super::single_message_panel::SINGLE_MESSAGE_PANEL_LIVE_BODY_BUDGET_BYTES;
        // Without a titled section there is no title to keep, so the plain trailing cut stays.
        let titled = sections[1..].iter().any(|section| {
            matches!(
                section.lines().next(),
                Some("Plan" | "Tasks" | "Subagents" | "Workflow")
            )
        });
        if over_footer_budget
            || (footer || titled)
                && super::super::formatting::discord_message_units(&lossless)
                    > STATUS_PANEL_MAX_CHARS
        {
            super::tool_activity::fit_sections(sections)
        } else {
            format_and_truncate_status_panel_sections(sections)
        }
    }
}

pub(super) fn format_and_truncate_status_panel_sections(sections: Vec<String>) -> String {
    truncate_status_panel_sections(
        sections
            .into_iter()
            .map(|section| {
                crate::services::terminal_status_formatting::format_subtext_block(&section)
            })
            .collect(),
    )
}

fn join_status_panel_sections(sections: &[String]) -> String {
    sections.join("\n\n")
}

/// #3394: drop whole trailing sections until the panel fits when possible; every return path passes through `repair_fence_parity` — a lone overflowing section is unit-truncated first, then fence-rebalanced, with a visible `...` marker appended after the rebalance.
pub(super) fn truncate_status_panel_sections(mut sections: Vec<String>) -> String {
    use super::super::{formatting as fmt, single_message_panel::repair_fence_parity};
    while sections.len() > 1
        && fmt::discord_message_units(&join_status_panel_sections(&sections))
            > STATUS_PANEL_MAX_CHARS
    {
        sections.pop();
    }
    let joined = join_status_panel_sections(&sections);
    if fmt::discord_message_units(&joined) <= STATUS_PANEL_MAX_CHARS {
        return repair_fence_parity(&joined);
    }
    let marker = "..."; // Preserve the visible degradation marker.
    let safe_end = fmt::byte_index_at_discord_message_units(
        &joined,
        STATUS_PANEL_MAX_CHARS.saturating_sub(fmt::discord_message_units(marker)),
    );
    format!("{}{marker}", repair_fence_parity(&joined[..safe_end]))
}

impl SubagentSlot {
    pub(super) fn is_unfinished_background(&self) -> bool {
        self.background && self.finished.is_none()
    }

    pub(super) fn is_terminal(&self) -> bool {
        self.finished.is_some() // #3391: terminal (✓/✗) once `finished` is set.
    }

    /// #3391: the ✓/✗ this slot renders (`None` while unfinished); single source for both render and the footer honesty gate.
    pub(super) fn terminal_marker(&self) -> Option<&'static str> {
        self.finished.map(|ok| if ok { "✓" } else { "✗" })
    }

    // #3391: eviction identity — launching `tool_use_id`, else `ordinal`.
    pub(super) fn identity(&self) -> super::completion_footer::SlotKey {
        use super::completion_footer::SlotKey;
        match self.tool_use_id.as_deref() {
            Some(id) => SlotKey::ToolUseId(id.to_string()),
            None => SlotKey::Ordinal(self.ordinal),
        }
    }
}

/// #4177: force any background subagent slot that is still unfinished AND silent
/// longer than `STUCK_BACKGROUND_TASK_TTL` to terminal failed. Without this
/// sweep, such a slot can survive residual-preserving resets as a ghost running
/// entry. Runs at turn boundaries and (#4396 point 2) on the periodic panel
/// render tick, so a long single turn bounds a stuck slot by the TTL instead of
/// by turn length. The return value is the number of slots
/// swept.
pub(super) fn force_abort_stuck_subagent_slots(
    slots: &mut [SubagentSlot],
    now: std::time::Instant,
) -> usize {
    let mut swept = 0usize;
    for slot in slots.iter_mut() {
        if slot.is_unfinished_background()
            && now.saturating_duration_since(slot.started_at) >= STUCK_BACKGROUND_TASK_TTL
        {
            slot.finished = Some(false);
            swept += 1;
        }
    }
    if swept != 0 {
        tracing::info!(
            target: "agentdesk::discord::live_panel",
            swept_subagents = swept,
            ttl_secs = STUCK_BACKGROUND_TASK_TTL.as_secs(),
            "#4177: swept stuck background subagent slots"
        );
    }
    swept
}

fn trim_subagents(slots: &mut Vec<SubagentSlot>, tombstones: &mut SubagentKeyTombstones) {
    while slots.len() > STATUS_PANEL_SUBAGENT_LIMIT {
        let remove_index = slots
            .iter()
            .position(|slot| slot.finished.is_some())
            .unwrap_or(0);
        // #4396 r3: the trimmed slot leaves the state — tombstone its keys.
        let removed = slots.remove(remove_index);
        tombstones.push_slot_keys(&removed, super::panel_now());
    }
}

pub(super) fn panel_time(
    base: std::time::Instant,
    offset: std::time::Duration,
) -> std::time::Instant {
    base + offset
}

pub(super) fn panel_now() -> std::time::Instant {
    let offset = std::time::Duration::ZERO;
    #[cfg(any(test, feature = "test-support"))]
    let offset = offset + super::test_clock::offset();
    panel_time(std::time::Instant::now(), offset)
}

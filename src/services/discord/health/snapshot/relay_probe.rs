//! Compose the relay verdict and apply its vote to the health snapshot.
//!
//! The expiry these operands can produce surfaces on
//! `DiscordHealthSnapshot::expired_relay_ledgers`, beside `degraded_reasons`
//! rather than inside it — it must not be silent, but must also not be
//! counted into the degraded axis (that conflation is the saturation #5942
//! reported).
//!
//! An empty vector is NOT the normal steady state; a reader must look at the
//! entry COUNT and `unobserved_for_secs`, never at emptiness. There is no such
//! reader in this repo yet — #5947 tracks adding one or removing the field.

use poise::serenity_prelude::ChannelId;
use tokio::time::{Instant, timeout_at};

use crate::services::discord::relay_health::{RelayActiveTurn, RelayHealthSnapshot};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::{ChannelMailboxSnapshot, channel_has_recovery_work};

use super::super::e2e_cells::E2eCells;
use super::super::reachability::composite::{
    IdleOutputEvidence, RelayVerdict, RelayVerdictProbe, RelayVerdictReport, RowlessTurn,
    apply_relay_verdict_polarity, observe_relay_health, outbound_quiet_long_enough,
};
use super::super::session_enrichment::{ExecutorWitness, SessionEnrichment};
use super::super::{HealthRegistry, ProviderEntry};
use super::HealthStatus;

fn mailbox_idle(mailbox: &ChannelMailboxSnapshot) -> bool {
    !mailbox.holds_input()
        && mailbox.pending_user_dispatch.is_none()
        && mailbox.cancel_token.is_none()
        && mailbox.active_request_owner.is_none()
        && mailbox.active_user_message_id.is_none()
        && mailbox.active_turn_nonce.is_none()
        && mailbox.turn_started_at.is_none()
        && !mailbox.clear_takes_injection_reservation
        && mailbox.recovery_started_at.is_none()
}

pub(super) struct RelayPolaritySinks<'a> {
    pub(super) degraded_reasons: &'a mut Vec<String>,
    pub(super) expired_relay_ledgers: &'a mut Vec<String>,
    pub(super) idle_unobserved_relays: &'a mut Vec<String>,
    pub(super) status: &'a mut HealthStatus,
}

pub(super) struct ChannelVerdictInput<'a> {
    pub(super) registry: &'a HealthRegistry,
    pub(super) entry: &'a ProviderEntry,
    pub(super) provider_kind: Option<&'a ProviderKind>,
    pub(super) channel: ChannelId,
    pub(super) session: &'a SessionEnrichment,
    pub(super) mailbox: &'a ChannelMailboxSnapshot,
    pub(super) relay_health: &'a RelayHealthSnapshot,
    pub(super) governs: bool,
    pub(super) finalizer_clear: bool,
    pub(super) deadline: Instant,
}

pub(super) struct ChannelRelayVerdict {
    verdict: RelayVerdict,
    governs: bool,
    idle: bool,
}

impl ChannelRelayVerdict {
    pub(super) async fn compose(
        input: ChannelVerdictInput<'_>,
        e2e_cells: &mut E2eCells,
        sinks: &mut RelayPolaritySinks<'_>,
    ) -> Self {
        let ChannelVerdictInput {
            registry,
            entry,
            provider_kind,
            channel,
            session,
            mailbox,
            relay_health,
            governs,
            finalizer_clear,
            deadline,
        } = input;
        let locally_idle = session.inflight_absence_confirmed
            && mailbox_idle(mailbox)
            && finalizer_clear
            && relay_health.pending_discord_callback_msg_id.is_none()
            && provider_kind.is_some_and(|provider| {
                matches!(
                    channel_has_recovery_work(provider, &entry.shared.token_hash, channel),
                    Ok(false)
                )
            });
        let no_owner = || {
            entry
                .shared
                .tmux_watchers
                .authoritative_session_bindings(channel)
                .is_empty()
        };
        let owner_unrecorded =
            locally_idle && !session.attached && session.tmux_session.is_none() && no_owner();
        let executor_witness = if owner_unrecorded {
            ExecutorWitness::Absent
        } else {
            ExecutorWitness::Unwitnessed
        };
        // The row's output path is only a divergence operand. The verdict never tails it.
        let operands = relay_verdict_probe_operands(
            executor_witness,
            relay_health,
            registry.started_at_unix(),
        );
        let (verdict, output_evidence) = observe_relay_health(RelayVerdictProbe {
            provider: provider_kind,
            channel_id: channel.get(),
            row_output_path: session
                .inflight
                .as_ref()
                .and_then(|state| state.output_path.as_deref()),
            registry_output_path: session.watcher_output_path.as_deref(),
            pane_idle_confirmed: operands.pane_idle_confirmed,
            rowless_turn: operands.rowless_turn,
            placeholder_present: operands.placeholder_present,
            executor: operands.executor,
            now_epoch_ms: operands.now_epoch_ms,
            process_started_at_epoch_ms: operands.process_started_at_epoch_ms,
        });
        let legacy = observes_legacy_relay(channel, provider_kind, owner_unrecorded, || {
            use crate::services::discord::inflight::PersistedHostLocator;
            use crate::services::session_host::{
                HostKind, HostKindMarker, marker_is_tmux, read_host_kind_marker,
            };

            session.watcher_attached
                || session.inflight.as_ref().is_some_and(|row| {
                    !row.terminal_delivery_completed()
                        && row.hosted_execution_nonce.is_none()
                        && !row.runtime_kind_unknown_on_disk
                        && match &row.host_locator {
                            Some(PersistedHostLocator::Known(locator)) => {
                                locator.host_kind == HostKind::Tmux
                            }
                            Some(PersistedHostLocator::Unknown(_)) => false,
                            None => row.tmux_session_name.as_deref().is_some_and(|name| {
                                !name.trim().is_empty()
                                    && !name.contains(['/', ':', '.'])
                                    && marker_is_tmux(&read_host_kind_marker(name))
                            }),
                        }
                })
                || (!owner_unrecorded
                    && entry
                        .shared
                        .tmux_watchers
                        .authoritative_session_bindings(channel)
                        .iter()
                        .any(|binding| {
                            read_host_kind_marker(&binding.tmux_session_name)
                                == HostKindMarker::Known(HostKind::Tmux)
                        }))
        });
        let cell = e2e_cells.contains(channel);
        if governs
            && legacy
            && cell
            && !verdict.permits_health()
            && !verdict.abstains_from_health_polarity()
        {
            e2e_cells.record_relay_alarm(channel, verdict.label());
        }
        let operational = governs && !cell;
        let operational_relay = operational && legacy;
        let idle = operational_relay
            && locally_idle
            && outbound_quiet_long_enough(
                operands.now_epoch_ms,
                relay_health.last_outbound_activity_ms,
            )
            && idle_relay_evidence(
                output_evidence,
                owner_unrecorded,
                provider_kind,
                session,
                deadline,
            )
            .await
            && (!owner_unrecorded || no_owner());
        let governs =
            operational_relay && !matches!(provider_kind, Some(ProviderKind::Antigravity));
        if idle {
            sinks.idle_unobserved_relays.push(format!(
                "relay_verdict_{}_{}_{channel}",
                verdict.label(),
                entry.name
            ));
        } else {
            apply_relay_verdict_polarity(
                governs || (operational && verdict.abstains_from_health_polarity()),
                &verdict,
                &entry.name,
                channel.get(),
                sinks.degraded_reasons,
                sinks.expired_relay_ledgers,
                sinks.status,
            );
        }
        Self {
            verdict,
            governs,
            idle,
        }
    }

    pub(super) fn report(&self) -> RelayVerdictReport {
        let mut report = RelayVerdictReport::of(&self.verdict, self.governs);
        report.health_polarity_abstained |= self.idle;
        report
    }
}

fn observes_legacy_relay(
    channel: ChannelId,
    provider: Option<&ProviderKind>,
    owner_unrecorded: bool,
    carries_legacy_output: impl FnOnce() -> bool,
) -> bool {
    use crate::services::session_host::thread_host::{self, Execution};

    if crate::services::tui_o::cutover::owns_output(channel.get()) {
        return false;
    }
    let Some(provider) = provider else {
        return true;
    };
    match thread_host::execution_for(channel.get(), provider) {
        Execution::Herdr(_) => carries_legacy_output(),
        Execution::Unknown if owner_unrecorded => {
            !matches!(thread_host::herdr_parent(channel.get()), Ok(Some(_)))
        }
        Execution::Tmux | Execution::Unknown => true,
    }
}

async fn idle_relay_evidence(
    evidence: IdleOutputEvidence,
    owner_unrecorded: bool,
    provider: Option<&ProviderKind>,
    session: &SessionEnrichment,
    deadline: Instant,
) -> bool {
    let source = match evidence {
        IdleOutputEvidence::NotObserved => return owner_unrecorded,
        IdleOutputEvidence::Unproved => return false,
        IdleOutputEvidence::Covered(source) => source,
    };
    let Some(provider) = provider.cloned() else {
        return false;
    };
    if Instant::now() >= deadline {
        return false;
    }
    let path = session.watcher_output_path.clone();
    let check = move || source.confirms_inactive(&provider, path.as_deref());
    matches!(
        timeout_at(deadline, tokio::task::spawn_blocking(check)).await,
        Ok(Ok(true))
    )
}

pub(super) struct RelayVerdictProbeOperands {
    pub(super) pane_idle_confirmed: bool,
    pub(super) rowless_turn: RowlessTurn,
    pub(super) placeholder_present: bool,
    /// #5942: three-valued execution-owner witness for the ledger TTL. Derived
    /// from the SAME observation `pane_idle_confirmed` is, so the two cannot
    /// disagree about whether a session was seen.
    pub(super) executor: ExecutorWitness,
    pub(super) now_epoch_ms: u64,
    pub(super) process_started_at_epoch_ms: u64,
}

pub(super) fn relay_verdict_probe_operands(
    executor: ExecutorWitness,
    relay_health: &RelayHealthSnapshot,
    process_started_at_unix: i64,
) -> RelayVerdictProbeOperands {
    // #5942 r3 (P1-B): `Present` ONLY. `pane_idle_confirmed` is 4987 §-1.4's
    // second incarnation-alive witness, so widening this to "not Absent" would
    // let `Unwitnessed` — "we could not check" — satisfy the alive gate and
    // compose to `Reachable`. §7.2 forbids exactly that reading, and §1.5 names
    // it the root defect of the predecessor design. Pinned by
    // `an_unwitnessed_executor_never_confirms_the_pane_idle_witness`.
    let pane_alive = matches!(executor, ExecutorWitness::Present);
    RelayVerdictProbeOperands {
        pane_idle_confirmed: pane_alive
            && matches!(relay_health.active_turn, RelayActiveTurn::None)
            && relay_health.idle_witness_tail_is_not_waiting(),
        rowless_turn: RowlessTurn::of(relay_health),
        executor,
        placeholder_present: relay_health.pending_discord_callback_msg_id.is_some(),
        now_epoch_ms: chrono::Utc::now().timestamp_millis().max(0) as u64,
        process_started_at_epoch_ms: process_started_at_unix.max(0).saturating_mul(1_000) as u64,
    }
}

// The watcher-state endpoint still takes the execution observation used by relay recovery.
pub(super) fn detail_executor_witness(
    tmux_session_alive: Option<bool>,
    tmux_session: Option<&str>,
) -> ExecutorWitness {
    match (tmux_session_alive, tmux_session) {
        (Some(true), _) => ExecutorWitness::Present,
        (Some(false), _) | (None, None) => ExecutorWitness::Absent,
        (None, Some(_)) => ExecutorWitness::Unwitnessed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::discord::relay_health::{RelayStallClassifier, RelayStallState};

    #[tokio::test]
    async fn unfinished_tmux_output_votes_after_herdr_cutover_even_before_mailbox_restore() {
        use crate::config::{RelayVerdictSource, session_hosts::force_for_test};
        use crate::services::discord::health::{
            build_health_snapshot, build_public_health_snapshot,
            reachability::composite::set_relay_verdict_source_for_tests,
        };
        use crate::services::discord::{inflight, runtime_bootstrap};
        use crate::services::session_host::{
            HostKind, HostedRuntimeLocator, record_tmux_host_marker, session_temp_path,
        };

        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let _source = set_relay_verdict_source_for_tests(RelayVerdictSource::Composite);
        let cases = [
            "registered",
            "restarting",
            "completed",
            "hosted",
            "herdr",
            "unknown-host",
            "unknown-runtime",
            "unreadable-marker",
            "explicit-tmux",
            "process",
        ];
        let parents = std::array::from_fn::<_, 10, _>(|i| (8_959_441_001 + i as u64, "test-node"));
        let _hosts = force_for_test(Some("test-node"), &parents);
        let registry = HealthRegistry::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        registry.register("claude".into(), shared.clone()).await;
        let provider = ProviderKind::Claude;
        for ((id, _), case) in parents.into_iter().zip(cases) {
            let name = format!("legacy-parent-{id}");
            let output = root.path().join(format!("{id}.jsonl"));
            std::fs::write(&output, b"").unwrap();
            if case != "restarting" {
                record_tmux_host_marker(&name);
            }
            let mut row = inflight::InflightTurnState::new(
                provider.clone(),
                id,
                None,
                7,
                12,
                13,
                "pending".into(),
                None,
                Some(name.clone()),
                Some(output.display().to_string()),
                None,
                0,
            );
            if case != "restarting" {
                shared.mailboxes.handle(ChannelId::new(id));
            }
            match case {
                "completed" => row.terminal_delivery_committed = true,
                "hosted" => row.hosted_execution_nonce = Some("hosted-turn".into()),
                "herdr" => std::fs::write(session_temp_path(&name, "host_kind"), "herdr").unwrap(),
                "unreadable-marker" => {
                    std::fs::write(session_temp_path(&name, "host_kind"), [0xff]).unwrap()
                }
                "explicit-tmux" | "process" => {
                    row.host_locator = Some(inflight::PersistedHostLocator::Known(
                        HostedRuntimeLocator {
                            execution_node: None,
                            host_kind: if case == "process" {
                                HostKind::Process
                            } else {
                                HostKind::Tmux
                            },
                            host_session_id: name.clone(),
                            pane: None,
                        },
                    ));
                }
                "unknown-host" => {
                    row.host_locator = Some(inflight::PersistedHostLocator::Unknown(
                        serde_json::json!({"host_kind": "future"}),
                    ))
                }
                _ => {}
            }
            inflight::save_inflight_state(&row).unwrap();
            if case == "unknown-runtime" {
                let path = inflight::inflight_state_path(
                    &inflight::inflight_runtime_root().unwrap(),
                    &provider,
                    id,
                );
                let mut saved: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                saved["runtime_kind"] = serde_json::json!("future");
                std::fs::write(path, serde_json::to_vec(&saved).unwrap()).unwrap();
            }
        }
        runtime_bootstrap::register_candidates(&shared, &provider, Vec::new());
        let public = build_public_health_snapshot(&registry).await;
        let detail = build_health_snapshot(&registry).await;
        let votes = parents.map(|(id, _)| {
            let alarm = format!("relay_verdict_unknown_claude_{id}");
            let vote = detail
                .mailboxes
                .iter()
                .find(|m| m.channel_id == id)
                .map(|m| m.reachability.governs_health_polarity);
            (
                vote,
                public.degraded_reasons.contains(&alarm),
                detail.degraded_reasons.contains(&alarm),
            )
        });
        assert_eq!(
            votes,
            cases.map(|case| {
                let legacy = matches!(case, "registered" | "restarting" | "explicit-tmux");
                (Some(legacy), legacy, legacy)
            }),
            "{cases:?}"
        );
        assert!(shared.mailbox_peek(ChannelId::new(parents[1].0)).is_none());
    }

    #[tokio::test]
    async fn nonlegacy_herdr_and_idle_children_do_not_vote_but_legacy_custody_does() {
        use crate::config::{RelayVerdictSource, session_hosts::force_for_test};
        use crate::services::discord::health::{
            build_health_snapshot, reachability::composite::set_relay_verdict_source_for_tests,
        };
        use crate::services::discord::host_teardown_gate::test_support::nameless_turn;
        use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
        use crate::services::session_host::{record_tmux_host_marker, thread_host};

        let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let _source = set_relay_verdict_source_for_tests(RelayVerdictSource::Composite);
        let parent = ChannelId::new(8_959_440_001);
        let child = ChannelId::new(8_959_440_002);
        let _hosts = force_for_test(Some("test-node"), &[(parent.get(), "test-node")]);
        let _relation = force_relation_for_test(
            child.get(),
            Relation::Child {
                parent: parent.get(),
            },
        );
        let registry = HealthRegistry::new();
        let shared = crate::services::discord::make_shared_data_for_tests();
        registry.register("claude".into(), shared.clone()).await;
        shared.mailboxes.handle(parent);
        shared.mailboxes.handle(child);
        let votes = |snapshot: &super::super::DiscordHealthSnapshot, channel: ChannelId| {
            snapshot
                .mailboxes
                .iter()
                .find(|m| m.channel_id == channel.get())
                .unwrap()
                .reachability
                .governs_health_polarity
        };
        let idle = build_health_snapshot(&registry).await;
        assert!(!votes(&idle, parent));
        assert!(!votes(&idle, child));

        let name = "legacy-parent-8959";
        record_tmux_host_marker(name);
        assert!(
            shared
                .tmux_watchers
                .restore_owner_channel_for_tmux_session(name, parent)
        );
        nameless_turn(&shared, child).await;
        let active = build_health_snapshot(&registry).await;
        assert!(votes(&active, parent));
        assert!(votes(&active, child));

        thread_host::record_judged(child.get(), &ProviderKind::Claude, Some(false));
        thread_host::record_judged(child.get(), &ProviderKind::Codex, Some(true));
        let mixed = build_health_snapshot(&registry).await;
        thread_host::record_judged(child.get(), &ProviderKind::Claude, None);
        thread_host::record_judged(child.get(), &ProviderKind::Codex, None);
        assert!(
            mixed
                .degraded_reasons
                .contains(&format!("relay_verdict_unknown_claude_{child}")),
            "{mixed:?}"
        );
    }

    /// The 2026-09-18 adk-dash-cc capture: token held, no inflight row, the
    /// pairing reconfirmed, three messages queued behind it.
    fn rowless_capture(turn_age_secs: Option<u64>) -> RelayHealthSnapshot {
        RelayHealthSnapshot {
            active_turn: RelayActiveTurn::Foreground,
            tmux_alive: Some(true),
            watcher_attached: true,
            mailbox_has_cancel_token: true,
            mailbox_active_user_msg_id: Some(1_573_221_600_000_000_000),
            mailbox_turn_started_at_ms: Some(1_000_000),
            mailbox_turn_age_secs: turn_age_secs,
            queue_depth: 3,
            unpaired_active_token_reconfirmed: true,
            ..RelayHealthSnapshot::test_snapshot()
        }
    }

    /// Health stops vouching for a rowless turn at 60 s while the stall
    /// classifier still waits 600 s to call it stuck. Literal ages, so moving
    /// either threshold — or re-tying one to the other — turns this red.
    #[test]
    fn health_grace_and_stall_threshold_for_a_rowless_turn_move_independently() {
        for (age, reachability, stalled) in [
            (0, RowlessTurn::WithinGrace, false),
            (59, RowlessTurn::WithinGrace, false),
            (60, RowlessTurn::OutlivedGrace, false),
            (599, RowlessTurn::OutlivedGrace, false),
            (600, RowlessTurn::OutlivedGrace, true),
            (738, RowlessTurn::OutlivedGrace, true),
        ] {
            let capture = rowless_capture(Some(age));
            assert_eq!(
                relay_verdict_probe_operands(ExecutorWitness::Present, &capture, 1).rowless_turn,
                reachability,
                "turn age {age}s"
            );
            assert_eq!(
                RelayStallClassifier::classify(&capture) == RelayStallState::UnpairedActiveToken,
                stalled,
                "stall classification at turn age {age}s"
            );
        }

        assert_eq!(
            RowlessTurn::of(&rowless_capture(None)),
            RowlessTurn::OutlivedGrace,
            "an unreadable turn age must not be read as inside the grace"
        );
        let unconfirmed = RelayHealthSnapshot {
            unpaired_active_token_reconfirmed: false,
            ..rowless_capture(Some(738))
        };
        assert_eq!(
            RowlessTurn::of(&unconfirmed),
            RowlessTurn::None,
            "an unreconfirmed pairing is not a rowless turn at any age"
        );
        // Snapshots are built freely outside the producer, so the reader holds
        // token-without-row itself rather than trusting the reconfirmation.
        for (label, snapshot) in [
            (
                "no token",
                RelayHealthSnapshot {
                    mailbox_has_cancel_token: false,
                    ..rowless_capture(Some(738))
                },
            ),
            (
                "row present",
                RelayHealthSnapshot {
                    bridge_inflight_present: true,
                    ..rowless_capture(Some(738))
                },
            ),
        ] {
            assert_eq!(RowlessTurn::of(&snapshot), RowlessTurn::None, "{label}");
        }
    }
}

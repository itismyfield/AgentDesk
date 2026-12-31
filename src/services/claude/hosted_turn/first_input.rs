use super::*;
use crate::services::claude_tui::guarded_outcome::{self, SubmissionError};
use crate::services::{session_host, tui_o::shadow::capture::file_identity};

mod submitted {
    use super::Attached;

    pub struct Submitted<T> {
        pub(crate) attached: Attached<T>,
        pub(super) transcript: String,
        pub(super) before: u64,
        pub(super) started_at: chrono::DateTime<chrono::Utc>,
    }
}

pub(crate) use submitted::Submitted;

pub(crate) type Written<T> = Result<Option<Submitted<T>>, SubmissionError>;

impl<T> Attached<T> {
    fn fresh_child(&self) -> Option<&dyn ChildExecution> {
        self.child
            .as_deref()
            .filter(|_| !self.bound && !self.awaiting_clear && !self.resumed)
    }

    fn admit_child(&self) -> Result<(), String> {
        let Some(child) = self.fresh_child() else {
            return Ok(());
        };
        let _permit = clear_epoch::current()
            .map(|scope| scope.check_epoch()?.begin_effect())
            .transpose()?;
        self.check_child(child, true)
    }

    fn check_child(&self, child: &dyn ChildExecution, publish: bool) -> Result<(), String> {
        let execution = (self.nonce.as_str(), self.physical.as_ref());
        let source = (self.session_id.as_str(), self.transcript.as_path());
        child.check_pending(execution, source, publish)
    }
}

pub(super) fn first_record(path: &Path, native: &str, identity: Option<(u64, u64)>) -> bool {
    use crate::services::claude_tui::source_verify::{
        FirstRecord, OpenedTranscript, observe_transcript,
    };
    matches!(observe_transcript(path),
        Ok(OpenedTranscript::Opened { file: SourceFileIdentity::Unix {dev, ino}, first: FirstRecord::Session(session) })
            if session == native && identity.is_none_or(|id| id == (dev, ino)))
}

pub(super) fn submit<T: Seat>(
    turn: &HostedTurn<'_>,
    to: (Attached<T>, bool),
    sender: &Sender<StreamMessage>,
) -> Result<Option<Submitted<T>>, String> {
    let input = (turn.owner.logical_key.as_str(), turn.cancel.as_deref());
    to.0.admit_child()?;
    T::write(input, to, turn.prompt, sender).map_err(SubmissionError::into_legacy)
}

pub(super) fn submit_owned<T: Seat>(
    turn: &HostedTurn<'_>,
    hook: crate::services::claude_tui::owner_input::LaunchHook,
    lineage: crate::services::claude_tui::owner_input::Lineage,
    (attached, first): (Attached<T>, bool),
    sender: &Sender<StreamMessage>,
) -> Result<Submitted<T>, String> {
    attached.admit_child()?;
    let (socket, pane) = attached
        .physical
        .clone()
        .ok_or("hosted turn: the execution has no pane")?;
    let logical = turn.owner.logical_key.clone();
    let target = serde_json::json!({"host":attached.target.host(),"owner":logical,
        "root":socket,"execution_nonce":attached.nonce});
    let transcript = attached.transcript.display().to_string();
    let source = match std::fs::metadata(&attached.transcript) {
        Ok(meta) if lineage == crate::services::claude_tui::owner_input::Lineage::Existing => {
            serde_json::json!({"kind":"existing","session_id":attached.session_id,
                "transcript":transcript,"file":file_identity(&meta),"offset":meta.len()})
        }
        _ => serde_json::json!({"kind":"pre_source","expected_session_id":attached.session_id,
            "expected_transcript":transcript,"binding_watermark":null}),
    };
    let (cancel, sender) = (turn.cancel.clone(), sender.clone());
    crate::services::claude_tui::owner_input::run_hosted_hook(
        hook,
        lineage,
        target,
        source,
        format!("{socket}#{pane}"),
        clear_epoch::scoped_effect(move |frame: String| {
            guarded_outcome::capture_preparation_value(|| {
                let input = (logical.as_str(), cancel.as_deref());
                let written = T::write(input, (attached, first), &frame, &sender)?;
                let submitted = written.ok_or_else(|| {
                    before_payload(&logical, "input cancelled before first key", None)
                })?;
                Ok(submitted)
            })
        }),
    )
}

pub(crate) fn run_input<T>(
    (logical, cancel): (&str, Option<&CancelToken>),
    attached: Attached<T>,
    sender: &Sender<StreamMessage>,
    type_in: impl FnOnce(&Attached<T>, u64, chrono::DateTime<chrono::Utc>) -> InputRun,
) -> Result<Option<(InputRun, Submitted<T>)>, SubmissionError> {
    let epoch_scope = clear_epoch::current();
    let checked = epoch_scope
        .as_ref()
        .map(|scope| scope.check_epoch())
        .transpose()
        .map_err(|error| before_payload(logical, &error, None))?;
    let path = attached.transcript.as_path();
    let transcript = path.display().to_string();
    let length = || std::fs::metadata(path).map_or(0, |meta| meta.len());
    let session_id = attached.session_id.clone();
    if let Some(token) = cancel {
        token.observe_native_session(&session_id);
    }
    let _ = sender.send(StreamMessage::Init {
        session_id: session_id.clone(),
        raw_session_id: Some(session_id),
    });
    let (before, started_at) = (length(), chrono::Utc::now());
    let start = || {
        let mut start = HostedTurnStart::at_end_of(&attached.nonce, path, Some(started_at));
        start.offset = before;
        start
    };
    let mut denied = None;
    let result = observed_input(cancel, start, || {
        crate::services::claude_tui::composer_lock::with_composer_mutation_lock(logical, || {
            let _permit = match checked
                .as_ref()
                .map(|checked| checked.begin_effect())
                .transpose()
            {
                Ok(permit) => permit,
                Err(detail) => {
                    denied = Some(detail);
                    return InputRun::Refused(
                        crate::services::claude_tui::host_input::InputRefusal::Conflict,
                    );
                }
            };
            if let Some(child) = attached.fresh_child()
                && let Err(error) = attached.check_child(child, false)
            {
                denied = Some(error);
                return InputRun::Refused(
                    crate::services::claude_tui::host_input::InputRefusal::Conflict,
                );
            }
            type_in(&attached, before, started_at)
        })
    });
    if let Some(scope) = epoch_scope {
        scope.finish_start();
    }
    if let Some(detail) = denied {
        return Err(before_payload(logical, &detail, None));
    }
    let HostedInputRun::Ran(run) = result? else {
        return Ok(None);
    };
    let submitted = Submitted {
        attached,
        transcript,
        before,
        started_at,
    };
    Ok(Some((run, submitted)))
}

pub(crate) fn ready_write<T>(
    logical: &str,
    attached: &Attached<T>,
    cancel: Option<&CancelToken>,
    send: impl FnOnce(bool) -> InputRun,
) -> InputRun {
    let path = attached.transcript.as_path();
    let clear = attached
        .awaiting_clear
        .then(|| composer::wait_for_clear(logical, &attached.nonce, path, cancel))
        .transpose();
    clear.map_or_else(std::convert::identity, |_| {
        let _ = composer::take_touched();
        if attached.bound && !attached.awaiting_clear {
            composer::run_followup(logical, path, cancel, || send(true))
        } else {
            composer::when_idle(logical, path, cancel, || send(false))
        }
    })
}

pub(crate) fn watch_retry<T: Seat>(logical: &str, attached: Attached<T>) {
    let session = logical.to_owned();
    let (clearing, bound) = (attached.awaiting_clear, attached.bound);
    let epoch = attached.nonce;
    let path = attached.transcript;
    crate::services::claude_tui::owner_input::record_preparation_watch(Box::new(move || {
        if attached.target.waiting_for_choice(bound && !clearing) {
            return crate::services::claude_tui::busy_inject::Screen::Blocked;
        }
        composer::retry_screen(&session, &path, clearing.then_some(epoch.as_str()), bound)
    }));
}

pub(crate) fn before_payload(
    logical: &str,
    detail: &str,
    unproven: Option<crate::services::claude_tui::readiness::Unproven>,
) -> SubmissionError {
    crate::services::claude_tui::owner_input::vetoed(detail);
    SubmissionError::Held(crate::services::claude_tui::input::PreparationHold {
        target: logical.into(),
        reason: "hosted_composer_not_ready",
        phase: crate::services::claude_tui::input::EffectPhase::BeforePayload,
        detail: detail.into(),
        unproven,
    })
}

fn publishes(
    logical: &str,
    nonce: &str,
    publish: impl FnOnce(&session_host::TmuxSourceAuthority<'_>),
) -> bool {
    session_host::with_tmux_source_authority(logical, |authority| {
        let live = !session_host::execution_closing(nonce);
        if live {
            publish(authority);
        }
        live
    })
}

#[cfg(any(test, feature = "test-support"))]
pub fn first_model_answer_for_test(
    path: &Path,
    session: &str,
    (start, end, file): (u64, u64, SourceFileIdentity),
) -> Option<serde_json::Value> {
    first_model_answer(path, session, (start, end, file))
}

fn first_model_answer(
    path: &Path,
    session: &str,
    (start, end, expected): (u64, u64, SourceFileIdentity),
) -> Option<serde_json::Value> {
    use std::io::{Read, Seek};

    let count = end.checked_sub(start)?;
    if !matches!(expected, SourceFileIdentity::Unix { .. }) {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    if SourceFileIdentity::from_open_file(&file) != expected || file.metadata().ok()?.len() < end {
        return None;
    }
    file.seek(std::io::SeekFrom::Start(start)).ok()?;
    let bytes = file.take(count.min(2 * 1024 * 1024));
    notice::model_answer(std::io::BufReader::new(bytes), session)
}

mod notice {
    pub(super) fn model_answer(
        input: impl std::io::BufRead,
        session: &str,
    ) -> Option<serde_json::Value> {
        input.split(b'\n').find_map(|line| {
            let record: serde_json::Value = serde_json::from_slice(&line.ok()?).ok()?;
            (record["type"] == "assistant"
                && record["sessionId"].as_str() == Some(session)
                && record["isSidechain"] != true)
                .then_some(record)
        })
    }
}

pub(super) fn observe<T: Seat>(
    turn: &HostedTurn<'_>,
    runtime: &Handle,
    submitted: Submitted<T>,
    sender: Sender<StreamMessage>,
    model_seen: Option<impl FnOnce(&str, &serde_json::Value)>,
) -> Result<(), String> {
    use crate::services::claude_tui::{readiness, source_verify};
    use crate::services::tui_prompt_dedupe::{self as dedupe, binding_context};

    let Submitted {
        attached,
        transcript,
        before,
        started_at,
    } = submitted;
    let path = attached.transcript.as_path();
    let length = || std::fs::metadata(path).map_or(0, |meta| meta.len());
    let token = turn.cancel.as_ref().ok_or(NO_SETTLEMENT_STATE)?;
    let Some(state) = token.hosted_interrupt_state() else {
        if cancel_requested(Some(token)) {
            return Ok(());
        }
        return Err(NO_SETTLEMENT_STATE.into());
    };
    if state.owner != turn.owner || hosted_provider_terminal_only(Some(token)).is_none() {
        return Err(NO_SETTLEMENT_STATE.into());
    }
    let start = before;
    let logical = turn.owner.logical_key.as_str();
    let launch_start = if attached.bound {
        None
    } else {
        readiness::launch_start_hook(logical, &attached.nonce, &attached.session_id, path)
    };
    let child = attached.fresh_child().is_some_and(ChildExecution::is_child);
    let transcript_ready = || {
        use source_verify::{FirstRecord, OpenedTranscript};
        !matches!(
            source_verify::observe_transcript(path),
            Ok(OpenedTranscript::Missing
                | OpenedTranscript::Opened {
                    first: FirstRecord::NotWritten,
                    ..
                })
        )
    };
    if !transcript_ready() {
        #[cfg(any(test, feature = "test-support"))]
        start_offset::test_hooks::poll(path);
        let started = Instant::now();
        let timeout = Duration::from_secs(120);
        let mut interval = Duration::from_millis(10);
        loop {
            if cancel_requested(Some(token)) {
                return Ok(());
            }
            if transcript_ready() {
                break;
            }
            if started.elapsed() >= timeout {
                tracing::warn!(logical, transcript_path = %transcript, timeout_secs = timeout.as_secs(),
                    "claude_tui transcript file did not appear after prompt submission");
                return Err(format!(
                    "timeout waiting for claude tui transcript file after {}s; capture_available=false; prompt_marker_detected=false",
                    timeout.as_secs()
                ));
            }
            std::thread::sleep(interval);
            interval = Duration::from_millis((interval.as_millis() as u64 * 3 / 2).min(500));
        }
    }
    if child && !first_record(path, &attached.session_id, None) {
        return Err("child transcript identity unverified".into());
    }
    let binding = |last_offset| {
        TuiRuntimeBinding::claude(
            transcript.clone(),
            Some(attached.session_id.clone()),
            last_offset,
        )
    };
    let mut bound = attached.bound;
    if !bound {
        let live = publishes(logical, &attached.nonce, |authority| {
            let published = dedupe::register_launched_tmux_runtime_binding_under_source_authority(
                authority,
                binding(start),
            );
            if let (true, Some(hook)) = (published, launch_start.as_ref())
                && dedupe::hosted_execution_is(logical, &attached.nonce)
                && matches!(binding_context::observe_spawn_nonce_marker(logical),
                    binding_context::SpawnNonceMarker::Known(nonce) if nonce == attached.nonce)
                && let Err(error) =
                    dedupe::reclaim_with_current_prompt(authority, &attached.session_id, hook)
            {
                tracing::warn!(logical, %error, "Claude launch source verification not persisted");
            }
        });
        bound = live
            && runtime.block_on(bind_once_logged(
                turn,
                &attached.nonce,
                attached.child.as_deref(),
            ));
    }
    let gone = || attached.target.gone();
    let ended = |at: (u64, SourceFileIdentity)| {
        let tail = terminal_replay::ended_tail(&transcript, at, started_at, gone)
            .or_else(|| (token.is_completion_cleanup() && length() == at.0).then(String::new));
        if tail.is_none() && state.user_stop.load(std::sync::atomic::Ordering::Acquire) {
            state.retry_on_activity(|id| {
                crate::services::claude_tui::activity::submitted(logical, &attached.nonce, id)
                    || attached.target.working()
            });
        }
        tail
    };
    let terminal = read_to_provider_terminal(&transcript, start, &sender, token, ended)?;
    if terminal.is_none() && token.is_completion_cleanup() {
        return Ok(());
    }
    let handoff_end = terminal.as_ref().map_or_else(length, |read| read.end);
    let live = publishes(logical, &attached.nonce, |authority| {
        let handoff = binding(handoff_end);
        dedupe::register_launched_tmux_runtime_binding_under_source_authority(authority, handoff);
    });
    if live && !bound {
        runtime.block_on(bind_once_logged(
            turn,
            &attached.nonce,
            attached.child.as_deref(),
        ));
    }
    let Some(read) = terminal else {
        return Ok(());
    };
    if live
        && read.kind.is_completed()
        && read.session_id.as_deref() == Some(attached.session_id.as_str())
        && let Some(model_seen) = model_seen
        && let Some(selector) = turn.model
        && let Some(answer) = first_model_answer(
            path,
            &attached.session_id,
            (
                read.start,
                read.end,
                SourceFileIdentity::Unix {
                    dev: read.file.0,
                    ino: read.file.1,
                },
            ),
        )
    {
        publishes(logical, &attached.nonce, |_| {
            if dedupe::hosted_execution_is(logical, &attached.nonce) {
                model_seen(selector, &answer);
            }
        });
    }

    let _ = sender.send(read.frame(&transcript, logical, token));
    let _ = sender.send(StreamMessage::RuntimeReady {
        handoff: RuntimeHandoff::ClaudeTui {
            transcript_path: transcript,
            tmux_session_name: logical.to_owned(),
            last_offset: handoff_end,
            turn_read: None,
        },
    });
    Ok(())
}

#[test]
fn c132_early_cancel_never_binds_or_announces_runtime() {
    regression_tests::c132_early_cancel_never_binds_or_announces_runtime();
}

#[cfg(test)]
pub mod regression_tests {
    use super::*;

    pub(super) fn c132_early_cancel_never_binds_or_announces_runtime() {
        use crate::services::session_host::{
            HostKind,
            registry::session_core_rig_tests::{FakeCore, boot_config},
        };
        let kind = HostKind::HerdrCore;
        let rig = FakeCore::start(kind);
        let boot = boot_config((NODE, "1", &ProviderKind::Claude), kind, &[&rig]);
        let registry_guard = crate::config::session_hosts::force_config_for_test(&boot);
        let root = tempfile::tempdir().unwrap();
        let root_guard =
            crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let entered = runtime.enter();
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/unused_c132")
            .unwrap();
        for (prepared, cancelled, cleanup, missing, wrong_owner) in [
            (false, true, false, false, false),
            (false, true, true, false, false),
            (true, true, false, false, false),
            (true, true, true, false, false),
            (false, false, false, true, false),
            (false, false, false, false, false),
            (true, false, false, false, true),
        ] {
            let logical = format!("c132-{}", uuid::Uuid::new_v4());
            let transcript = root.path().join(format!("{logical}.jsonl"));
            let (owner, attached) = regression_attached(&rig, &logical, &transcript);
            let token = Arc::new(CancelToken::new());
            if prepared {
                let mut other = owner.clone();
                if wrong_owner {
                    other.logical_key.push_str("-other");
                }
                token.prepare_hosted_interrupt(ProviderKind::Claude, &other);
            }
            token
                .cancelled
                .store(cancelled, std::sync::atomic::Ordering::Release);
            if cleanup {
                token.mark_completion_cleanup();
            }
            let turn = HostedTurn {
                pool: &pool,
                owner,
                channel_id: 1,
                endpoint: HostedLaunchEndpoint {
                    execution_node: NODE.into(),
                    config_key: KEY.into(),
                    socket_addr: rig.socket().display().to_string(),
                    session_name: SESSION.into(),
                },
                row: None,
                prompt: "never sent",
                working_dir: "/tmp",
                session_id: None,
                force_fresh: false,
                system_prompt: None,
                model: None,
                effort: None,
                fast_mode: None,
                hook_endpoint: None,
                cancel: (!missing).then_some(token),
            };
            let submitted = Submitted {
                attached,
                transcript: transcript.display().to_string(),
                before: 17,
                started_at: chrono::Utc::now(),
            };
            let (sender, receiver) = std::sync::mpsc::channel();
            let result = observe(
                &turn,
                &runtime.handle(),
                submitted,
                sender,
                None::<fn(&str, &serde_json::Value)>,
            );
            assert_eq!(
                result,
                if cancelled {
                    Ok(())
                } else {
                    Err(NO_SETTLEMENT_STATE.into())
                }
            );
            let frames: Vec<_> = receiver.try_iter().collect();
            assert!(
                !frames
                    .iter()
                    .any(|frame| matches!(frame, StreamMessage::RuntimeReady { .. })),
                "early cancellation announced a successful runtime: cleanup={cleanup}"
            );
            assert!(
                crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(&logical)
                    .is_none(),
                "early cancellation registered a runtime: cleanup={cleanup}"
            );
            assert!(!transcript.exists());
        }
        drop(entered);
        drop(registry_guard);
        drop(root_guard);
    }

    const NODE: &str = "test-node";
    const KEY: &str = "core";
    const SESSION: &str = "agentdesk";

    fn regression_attached(
        rig: &session_host::registry::session_core_rig_tests::FakeCore,
        logical: &str,
        transcript: &Path,
    ) -> (HostedOwner, Attached<session_host::registry::CoreExecution>) {
        use crate::db::dispatched_sessions::hosted_execution::{
            HostedLocation, SourceRef, test_support,
        };
        let nonce = "00112233445566778899aabbccddee01";
        let owner = HostedOwner {
            provider: "claude".into(),
            discord_token_hash: "test".into(),
            channel_id: "1".into(),
            logical_key: logical.into(),
            owner_node: NODE.into(),
            runtime_root: "test".into(),
        };
        let record = HostedExecution {
            ownership: Default::default(),
            launch: None,
            direct: false,
            schema: 1,
            state: HostedState::Bound,
            execution_nonce: nonce.into(),
            owner: owner.clone(),
            location: Some(HostedLocation {
                host: "herdr_core".into(),
                execution_node: NODE.into(),
                endpoint_config_key: KEY.into(),
                socket_addr: rig.socket().display().to_string(),
                named_session: SESSION.into(),
                pane_id: logical.into(),
            }),
            expected: Some(test_support::expected(nonce, 100)),
            source_ref: SourceRef {
                runtime_root: "test".into(),
                channel: "1".into(),
                provider: "claude".into(),
                logical_key: logical.into(),
                execution_nonce: nonce.into(),
                initial_source: None,
                baseline_event_seq: None,
            },
        };
        crate::services::claude_tui::readiness::test_support::pre_source(logical, transcript);
        (
            owner,
            Attached {
                nonce: nonce.into(),
                session_id: "regression-native".into(),
                transcript: transcript.to_path_buf(),
                target: session_host::registry::CoreExecution::of(&record).unwrap(),
                bound: true,
                resumed: false,
                awaiting_clear: false,
                physical: None,
                child: None,
            },
        )
    }
}

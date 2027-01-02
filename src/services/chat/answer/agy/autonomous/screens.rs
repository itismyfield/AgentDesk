use super::super::{boot_recovery::*, producer, projection::AgyProjection, recovery};
use super::*;
use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, external};
use crate::services::{
    agy_acp::relay::launch::Screen,
    chat::{
        external_sessions::binding::{Change, Window, screen_window, settle_ended},
        queue_dispatch::canary_workspace::watch_directory,
        watch::{activity::choice_window, supervisor::TICK},
    },
    session_host::{
        hosted::external_probe,
        model::{HostError, HostStatusObservation::*, Osc7501State},
        registry::CoreExecution,
        terminal_choice::registration,
    },
    tui_o::{cutover, store::agy_delivery::Terminal},
};

struct ScreenMenu<'a>(u64, &'a str);

impl Drop for ScreenMenu<'_> {
    fn drop(&mut self) {
        choice_window::forget_execution(self.0, self.1);
    }
}

static MISSING_WATCH_WARNED: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);

fn is_missing_watch_dir(error: &notify::Error) -> bool {
    matches!(error.kind, notify::ErrorKind::PathNotFound)
        || matches!(&error.kind, notify::ErrorKind::Io(io) if io.kind() == ErrorKind::NotFound)
}

fn observe_screen_dir(
    channel: u64,
    parent: &std::path::Path,
    tx: watch::Sender<bool>,
) -> Option<(notify::RecommendedWatcher, PathBuf)> {
    match watch_directory(parent, tx) {
        Ok(watch) => {
            if watch.1 == parent {
                MISSING_WATCH_WARNED
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(parent);
            }
            Some(watch)
        }
        Err(error) => {
            let should_warn = !is_missing_watch_dir(&error)
                || MISSING_WATCH_WARNED
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(parent.to_path_buf());
            if should_warn {
                tracing::warn!(channel, %error, "agy screen watch unavailable");
            }
            None
        }
    }
}

pub(crate) async fn restore<P: LatePort, D: DeliveryLease + 'static>(
    scope: &RecoveryScope<'_>,
    ports: impl Fn() -> (D, AgyProjection),
    only: Option<u64>,
    connect: impl Future<Output = Option<Arc<P>>> + Clone,
) -> Option<()> {
    let boot = cutover::boot_snapshot()?;
    let node = crate::config::session_hosts::local_node();
    type Row = (String, String, Option<serde_json::Value>, bool);
    let rows = sqlx::query_as::<_, Row>(
        "SELECT s.channel_id,s.raw_provider_session_id,s.hosted_execution,e.bind_state IS NOT DISTINCT FROM 'registered'
        FROM sessions s LEFT JOIN external_threads e ON e.thread_id=s.channel_id
        WHERE s.provider='antigravity' AND s.identity_kind='discord_channel' AND s.instance_id=$1
        AND s.discord_token_hash=$2 AND ($3::text IS NULL OR s.channel_id=$3)
        AND s.raw_provider_session_id IS NOT NULL AND e.bind_state IS DISTINCT FROM 'released'")
    .bind(&node).bind(scope.token_hash).bind(only.map(|id| id.to_string()))
    .fetch_all(scope.pool).await;
    let attach = async |(id, raw, record, original): Row| {
        let dest = id.parse::<NonZeroU64>().ok()?;
        let conversation = Uuid::parse_str(&raw).ok()?;
        let channel = dest.get();
        let (gate, epoch) = recovery_fence(&boot, scope.provider, channel).await?;
        let registered = || registration(channel).is_some_and(|r| r.native_session == raw);
        let (tx, mut changed) = watch::channel(true);
        let (execution, host, mut window) = match HostedRecord::decode(record.as_ref()) {
            HostedRecord::Known(r)
                if scope.owns(&r, channel, node.as_deref()) && recovery::screen_record(&r) =>
            {
                let key = Uuid::parse_str(&r.execution_nonce).ok()?;
                let host = producer::hosted_screen(&r, &gate, Some((epoch, changed.clone())))?;
                let window = screen_window(scope.pool, channel, &raw).await.ok()?;
                (key, Some((host, r)), window)
            }
            HostedRecord::Legacy if original && registered() => {
                let read = Window::update(scope.pool, channel, Change::Read);
                (conversation, None, read.await.ok()??)
            }
            _ => {
                signal_screen(channel, false);
                return None;
            }
        };
        let mut start = window.cursor();
        (start < window.limit()).then_some(())?;
        let signal = Some(((conversation, epoch), tx.clone()));
        if only.is_some() {
            signal_screen(channel, true);
        }
        let (seat, _, activity) = seat(channel, scope.provider.as_str(), execution, signal, None)?;
        let parent = window.path.parent()?.to_owned();
        let (pool, port) = (scope.pool.clone(), connect.clone().await?);
        let (delivery, projection) = ports();
        let watcher = Watcher {
            seat,
            gate,
            epoch,
            port: port.late_port(),
            root: scope.root.into(),
            delivery,
            projection,
        };
        tokio::spawn(async move {
            let _menu = host
                .as_ref()
                .map(|(_, r)| ScreenMenu(channel, &r.execution_nonce));
            let observe = || observe_screen_dir(channel, &parent, tx.clone());
            let mut directory = observe()?;
            let shared = &watcher.projection.0;
            let mut owner = watcher.gate.subscribe();
            let (mut shown, mut listening) = (None, None);
            let (mut pending, mut warned) = (false, false);
            let (mut seen, mut sent) = (HashSet::new(), HashSet::new());
            changed.mark_changed();
            'wake: loop {
                let (expired, tick) = tokio::select! {
                    biased;
                    _ = owner.wait_for(|now| now.epoch()!=Some(epoch)) => return None,
                    _ = changed.changed() => (false, false),
                    _ = tokio::time::sleep(Duration::from_secs(30)), if pending => (true, false),
                    _ = tokio::time::sleep(TICK), if !pending && host.is_some() => (false, true),
                };
                if !tick && directory.1 != parent {
                    if !*changed.borrow_and_update() {
                        return None;
                    }
                    if parent.ancestors().find(|at| at.is_dir()) != Some(directory.1.as_path()) {
                        directory = observe()?;
                        changed.mark_changed();
                    }
                    continue;
                }
                let transition = shared.session_transition_locks.lock(dest.into());
                let _lock = transition.lock_owned().await;
                let expired = expired && !changed.has_changed().unwrap_or(true);
                if !*changed.borrow() || watcher.gate.current().epoch() != Some(epoch) {
                    return None;
                }
                let active = shared.has_active_recorded_mailbox(channel);
                if !pending && active.await.unwrap_or(true) {
                    continue;
                }
                let (rest, gone, working) = if let Some((host, _)) = &host {
                    match host.status().await {
                        Ok(Exited) if directory.1 != parent => return None,
                        Ok(Exited) => (true, true, false),
                        _ if tick => continue,
                        Ok(Reported(status)) => {
                            let blocked = status.state == Osc7501State::Blocked;
                            warned &= blocked;
                            if pending && blocked && !warned {
                                let why = "작업 창에서 권한을 확인하거나 질문에 답해 주세요.";
                                let notice = shared.say_notice(dest.into(), why, true, "답변 대기");
                                warned = notice.await.is_ok();
                            }
                            (status.rests(), false, status.state == Osc7501State::Working)
                        }
                        _ => (false, false, false),
                    }
                } else {
                    let ended = external_probe::available(channel, "antigravity").await;
                    (true, ended, !ended)
                };
                let timeout = expired
                    && (host.is_some() || external::detached(&pool, &id).await.unwrap_or(false));
                use crate::services::tui_o::store::agy_delivery::{self as journal, with_history};
                let open = journal::active(&watcher.root, channel).ok()?;
                let states = with_history(open, &watcher.root, channel, &mut seen).ok()?;
                let mut blocked = false;
                for state in states {
                    match (state.is_terminal(), state.autonomous(), state.sealed()) {
                        (false, true, _) => continue,
                        (false, _, false) => {
                            blocked = true;
                            continue;
                        }
                        _ => {}
                    }
                    let same = state.recorded_source().is_ok_and(|(seal, _)| {
                        matches!(seal.terminal, Terminal::Done { conversation: id, .. } if id == conversation)
                    });
                    let Some(live) = state.live else { continue };
                    if same || live.execution_nonce == execution {
                        sent.extend(live.screen_inputs);
                    }
                }
                if blocked {
                    continue 'wake;
                }
                let source = (dest, execution, conversation);
                let at = (window.path.clone(), start);
                let limit = async {
                    let next = Window::update(&pool, channel, Change::Read).await?;
                    let same = next.filter(|w| w.path == window.path);
                    window = same.ok_or("agy window changed")?;
                    Ok(window.limit())
                };
                let read = Screen::typed(at, source, &sent, (rest, timeout, gone), limit);
                let (end, prompts) = read.await.ok()?;
                pending = prompts.last().is_some_and(|p| p.terminal.is_none());
                activity.send_modify(|state| {
                    state
                        .progress
                        .observe(prompts.last().filter(|_| working && !gone), Some(end))
                });
                for prompt in &prompts {
                    if !watcher.post(prompt, &mut shown).await.ok()? && prompt.terminal.is_some() {
                        return None;
                    }
                }
                if !pending && (end >= window.limit() || gone && window.limit() == u64::MAX) {
                    let close = Window::update(&pool, channel, Change::Close(&window, end));
                    if close.await.ok()?.is_none() {
                        changed.mark_changed();
                        continue;
                    }
                    drop(_lock);
                    if window.limit() != u64::MAX {
                        settle_ended(shared, &pool, &shared.provider, Some(&id)).await;
                    }
                    return Some(true);
                }
                if !pending {
                    start = end;
                    listening = None;
                } else if let Some((_, record)) = host.as_ref().filter(|_| listening.is_none()) {
                    let record = record.clone();
                    let (stop, subscription) = oneshot::channel::<()>();
                    listening = Some(subscription);
                    let tx = tx.clone();
                    tokio::task::spawn_blocking(move || {
                        let core = CoreExecution::of(&record)?;
                        let mut events = core.host().subscribe_osc_events(core.session()).ok()?;
                        while !stop.is_closed() {
                            match events.next_event(std::time::Instant::now() + POLL) {
                                Err(HostError::Timeout) => continue,
                                Ok(Some(_)) => {
                                    tx.send_if_modified(|open| *open && !stop.is_closed())
                                }
                                _ => break,
                            };
                        }
                        Some(())
                    });
                }
            }
        });
        Some(())
    };
    for row in rows.ok()? {
        let _ = attach(row).await;
    }
    Some(())
}

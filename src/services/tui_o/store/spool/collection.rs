use super::*;
use crate::services::agent_protocol::claude_record::{ClaudeRecord, OpenPrompts};
use crate::services::tui_o::shadow::identity::{
    RecordFact, classify_with_version, codex_async_question,
};
use crate::services::tui_o::shadow::unit_plan::split_payload;
use crate::services::tui_o::shadow::{ShadowProvider, TURN_SUMMARY_SUFFIX, UnitKey, UnitKind};
use crate::services::tui_o::store::ledger::settlement::ReplayScope;
use crate::services::tui_prompt_dedupe::claude_notice_input;
use std::time::{Duration, SystemTime};

const SPOOL_RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);

impl super::super::rotation::SourceLink {
    pub(in crate::services::tui_o) fn spool_gc_start(&self) -> Option<(u64, u64)> {
        let super::super::rotation::Boundary::Owed { from } = self.boundary else {
            return None;
        };
        self.hot_candidate
            .as_ref()
            .is_none_or(|hot| self.parent.as_ref() == Some(&hot.parent))
            .then_some((self.seq, from))
    }

    pub(in crate::services::tui_o) fn spool_parents(&self) -> impl Iterator<Item = &SourceId> {
        self.parent
            .iter()
            .chain(self.hot_candidate.iter().map(|hot| &hot.parent))
    }
}

#[derive(Default)]
struct OwnTurn {
    marks: std::collections::HashSet<String>,
    prompts: OpenPrompts,
}

fn tail_settled(
    ledger: &LedgerState,
    (channel_id, provider): (u64, ShadowProvider),
    source: &SourceId,
    record: &CapturedRecord,
    version: u32,
    mut own: Option<&mut OwnTurn>,
) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&record.line) else {
        return record.line.iter().all(u8::is_ascii_whitespace);
    };
    let unit = |native_key: String, kind| UnitKey {
        channel_id,
        provider,
        native_key,
        kind,
    };
    let delivered = |native_key, kind, pieces: usize| {
        let key = unit(native_key, kind);
        (0..pieces.max(1) as u32).all(|index| ledger.delivered(&key, index))
    };
    let notices = ledger.input_notices();
    let (row, input) = (ClaudeRecord::new(&value), claude_notice_input(&value));
    let settled = if let Some(turn) = &mut own {
        let refused = turn.prompts.refused(row);
        if refused.is_some() {
            turn.marks.clear();
        }
        let refused = refused.map(|prompt| format!("{prompt}#safety_classifier"));
        refused.is_none_or(|notice| delivered(notice, UnitKind::Body, 1))
    } else {
        let id = (source.clone(), record.start, record.end);
        !(provider == ShadowProvider::Claude && row.refusal())
            && (input.is_none()
                || notices.evidence.contains_key(&id)
                || notices.settled.contains_key(&id))
    };
    if !settled {
        return false;
    }
    classify_with_version(provider, &value, version)
        .into_iter()
        .all(|fact| match fact {
            RecordFact::Unit(key, kind, content) => {
                if let Some(turn) = &mut own {
                    turn.marks.insert(format!("{key}#turn"));
                }
                delivered(key, kind, split_payload(&content, version).0.len())
            }
            RecordFact::Announced(key, kind) => {
                codex_async_question(&value) || delivered(key, kind, 1)
            }
            RecordFact::Blocked(_) => false,
            RecordFact::Idle(_) => {
                value
                    .pointer("/payload/error")
                    .is_none_or(serde_json::Value::is_null)
                    && ledger.summary_turn_marks().into_iter().all(|mark| {
                        let first = mark.strip_suffix("#turn").unwrap_or(&mark);
                        own.as_ref().is_some_and(|turn| !turn.marks.contains(&mark))
                            || delivered(format!("{first}{TURN_SUMMARY_SUFFIX}"), UnitKind::Tool, 1)
                    })
            }
            RecordFact::TurnStart(_) => {
                own.iter_mut().for_each(|turn| turn.marks.clear());
                true
            }
            RecordFact::Prompt(..) | RecordFact::Assistant | RecordFact::UnplacedResumeChrome => {
                true
            }
        })
}

impl super::super::OStore {
    pub(in crate::services::tui_o) fn foreign_output_settled(
        root: &Path,
        channel: u64,
        provider: Option<ShadowProvider>,
    ) -> Option<bool> {
        use super::super::{LEDGER_FILE, agy_delivery, ledger, source_refresh};
        use crate::services::tui_o::shadow::capture::Fingerprint;

        let store = Self::existing(root)?;
        let dir = store.channel_dir(channel);
        let mut entries = std::fs::read_dir(&dir).ok()?;
        let recorded_only = entries.next()?.ok()?.file_name() == agy_delivery::DIR
            && entries.next().transpose().ok()?.is_none();
        let _snapshot = if recorded_only {
            None
        } else {
            Some(source_refresh::snapshot(&dir).ok()??)
        };
        let era = store.read_era().ok()?;
        let records = agy_delivery::survey(root, channel).ok()?;
        if !records.iter().all(agy_delivery::plan::Plan::delivered) {
            return Some(false);
        }
        if recorded_only {
            let delivered = !records.is_empty() || agy_delivery::has_archive(root, channel).ok()?;
            return Some(delivered && era.is_none_or(|e| !e.initial_channels.contains(&channel)));
        }
        era?;
        let init = store.read_init(channel).ok()??;
        let stamp = || {
            [LEDGER_FILE, CURSOR_DIR, SPOOL_DIR, "."].map(|name| {
                let meta = stat::link(dir.join(name)).ok()?;
                if (name == LEDGER_FILE && meta.is_file()) || (name != LEDGER_FILE && meta.is_dir())
                {
                    Fingerprint::of(&meta).ok()
                } else {
                    None
                }
            })
        };
        let before = stamp();
        if before.contains(&None) {
            return None;
        }
        let mut file =
            durable::LockedFile::try_shared(File::open(dir.join(LEDGER_FILE)).ok()?).ok()?;
        let ledger = ledger::read_only(&mut file, init.initial_anchor).ok()?;
        if !ledger.foreign_posts_settled(channel) {
            return Some(false);
        }
        let provider = provider.or_else(|| ledger.posted_provider());
        let rotation = store.peek_rotation(channel).ok()?;
        let settled = visit_sources(&dir, &init, |key, stored, origin, mut paths| {
            let cursor = &stored.cursor;
            let source = &cursor.source;
            if !cursor.retired {
                let meta = stat::path(&source.path)?;
                if !meta.is_file()
                    || file_match(source, file_identity(&meta)) != FileMatch::Exact
                    || meta.len() != cursor.captured_through
                {
                    return Ok(false);
                }
            }
            let Some(scope) = rotation.delivery_scope(key, source, &ledger) else {
                return Ok(false);
            };
            let mut end = ledger.gc_through(source).unwrap_or(origin);
            if let Some(&(start, _)) = ledger.gc_segments(source).first()
                && start != origin
            {
                return Ok(false);
            }
            if !paths.is_empty() {
                let mut proofs = replay::governing_proofs(
                    cursor,
                    stored.settled_replay.as_ref(),
                    ledger.settled_replay(source),
                );
                let proof = proofs.next();
                if proof.is_some_and(|candidate| {
                    !candidate.open_holes.is_empty()
                        || (candidate.bind_seq, candidate.owed_from) != scope
                }) || proofs.any(|other| !other.open_holes.is_empty())
                {
                    return Ok(false);
                }
                paths.sort_unstable_by_key(|(start, _)| *start);
                let mut newest_version = 0;
                for (start, path) in paths {
                    if start != end {
                        return Ok(false);
                    }
                    let certified = match proof {
                        Some(proof) => proof.probe_segment(source, start, &path)?,
                        None => None,
                    };
                    let mut settled = true;
                    let scan = if let Some(scan) = certified {
                        scan
                    } else {
                        let proven = match proof.and_then(|proof| proof.manifest(start)) {
                            None => start,
                            Some(old) => match &stored.spool_tip {
                                Some(tip)
                                    if tip.proves_extension(old)
                                        && tip.manifest.probe_segment(source, &path)?.is_some() =>
                                {
                                    old.end
                                }
                                _ => return Ok(false),
                            },
                        };
                        let (header, _) =
                            read_header(&path, &mut BufReader::new(File::open(&path)?))?;
                        let version = header.identity_version;
                        let owed_from = proven.max(scope.1);
                        scan_segment(&path, |frame| {
                            settled &= match &frame {
                                SpoolFrame::Record(r) if r.start >= owed_from => provider
                                    .is_some_and(|p| {
                                        let route = (channel, p);
                                        tail_settled(&ledger, route, source, r, version, None)
                                    }),
                                _ => !frame.misplaced_skip(origin),
                            };
                        })?
                    };
                    if !settled
                        || scan.torn
                        || !scan.header.continues(source, start, newest_version)
                    {
                        return Ok(false);
                    }
                    newest_version = scan.header.identity_version;
                    end = scan.end;
                }
            }
            Ok(end == cursor.captured_through)
        })
        .ok()?;
        Some(
            stamp() == before
                && settled.values().all(|v| *v)
                && rotation.links.keys().all(|key| settled.contains_key(key)),
        )
    }
}

impl ChannelStore {
    pub(in crate::services::tui_o) fn first_missed_output(
        &mut self,
        link: &super::super::rotation::SourceLink,
        provider: ShadowProvider,
        through: u64,
    ) -> Result<std::task::Poll<Option<chrono::DateTime<chrono::Utc>>>, StoreError> {
        use crate::services::session_host::terminal_choice::{stream_closed, streamed};
        use std::task::Poll;
        let source = &link.source;
        let channel = self.init.channel;
        let (mut end, mut own) = (0, OwnTurn::default());
        let mut missed = None;
        let mut waiting = self.ledger.violation().is_some();
        self.for_each_frame_with_ledger(source, |frame, version, ledger| {
            if waiting || frame.start() >= through {
                return;
            }
            let SpoolFrame::Record(r) = frame else {
                waiting = true;
                return;
            };
            waiting = r.start != end;
            end = r.end;
            let (name, path) = (&source.session_id, &source.path);
            if stream_closed(channel, name, path, (r.start, r.end))
                || tail_settled(
                    ledger,
                    (channel, provider),
                    source,
                    &r,
                    version,
                    Some(&mut own),
                )
            {
                return;
            }
            waiting |= streamed(channel, name, path, r.start);
            if missed.is_none() {
                let row: serde_json::Value = serde_json::from_slice(&r.line).unwrap_or_default();
                missed = Some(
                    row["timestamp"]
                        .as_str()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(link.committed_at),
                );
            }
        })?;
        Ok(if waiting || end != through {
            Poll::Pending
        } else {
            Poll::Ready(missed)
        })
    }

    pub(in crate::services::tui_o) fn outlived_retention(at: SystemTime, now: SystemTime) -> bool {
        now.duration_since(at)
            .is_ok_and(|age| age >= SPOOL_RETENTION)
    }

    pub(in crate::services::tui_o) fn retained_spools(
        &self,
    ) -> impl Iterator<Item = (&Cursor, usize, Option<SystemTime>)> {
        self.sources
            .values()
            .filter(|spool| !spool.segments.is_empty())
            .map(|spool| {
                let expiry = spool
                    .spool_tip
                    .as_ref()
                    .and_then(|tip| tip.manifest.modified.checked_add(SPOOL_RETENTION));
                (&spool.cursor, spool.segments.len(), expiry)
            })
    }

    pub(in crate::services::tui_o) fn spool_collection_guard(
        &self,
        source: &SourceId,
    ) -> Result<Option<impl Drop + use<>>, StoreError> {
        let Some(guard) = super::super::source_refresh::snapshot(&self.dir)? else {
            return Ok(None);
        };
        let rotation = self.rotation_unlocked()?;
        let pinned = rotation.links.values().any(|link| {
            link.spool_parents().any(|parent| parent == source)
                || (&link.source == source && link.spool_gc_start().is_none())
        });
        Ok((!pinned).then_some(guard))
    }

    pub(in crate::services::tui_o) fn full_spool_proof(
        &self,
        source: &SourceId,
        scope: ReplayScope,
    ) -> bool {
        self.sources.get(&source_key(source)).is_some_and(|spool| {
            spool
                .replay_proof_for_scope(&self.ledger, scope)
                .ok()
                .flatten()
                .is_some_and(|proof| proof.captured_through == spool.cursor.captured_through)
        })
    }

    pub(in crate::services::tui_o) fn pending_spool_notice(&self, source: &SourceId) -> bool {
        let notices = self.ledger.input_notices();
        notices.evidence.iter().any(|(id, e)| {
            &id.0 == source
                && !notices.unresolved.contains_key(id)
                && !notices.terminal(&self.ledger, id, e)
        })
    }

    pub(in crate::services::tui_o) fn certify_spool_collection(
        &mut self,
        source: &SourceId,
        scope: ReplayScope,
        now: SystemTime,
    ) -> Result<bool, StoreError> {
        self.mutate(|store| {
            let ledger = &store.ledger;
            if ledger.unresolved().is_some()
                || ledger.violation().is_some()
                || !store.gc_allowed(source)?
            {
                return Ok(false);
            }
            let notices = ledger.input_notices();
            let key = source_key(source);
            let Some(spool) = store.sources.get_mut(&key) else {
                return Ok(false);
            };
            let Some(last) = spool.segments.last() else {
                return Ok(false);
            };
            let stamp = last.manifest()?;
            if stamp.end != spool.cursor.captured_through
                || spool
                    .spool_tip
                    .as_ref()
                    .is_none_or(|tip| tip.manifest != stamp)
            {
                return Ok(false);
            }
            let expired = Self::outlived_retention(stamp.modified, now);
            if !expired && !spool.cursor.retired {
                return Ok(false);
            }
            if !expired
                && replay::governing_proofs(
                    &spool.cursor,
                    spool.settled_replay.as_ref(),
                    ledger.settled_replay(source),
                )
                .flat_map(|proof| &proof.open_holes)
                .any(|hole| {
                    let id = (
                        source.clone(),
                        hole.source_range.start,
                        hole.source_range.end,
                    );
                    !notices
                        .evidence
                        .get(&id)
                        .is_some_and(|e| notices.terminal(ledger, &id, e))
                })
            {
                return Ok(false);
            }
            if spool
                .replay_proof_for_scope(ledger, scope)?
                .is_some_and(|proof| {
                    proof.captured_through == spool.cursor.captured_through
                        && proof.open_holes.is_empty()
                })
            {
                return Ok(true);
            }
            let Some(proof) = spool.certify(scope, &[], None)? else {
                return Ok(false);
            };
            spool.save_replay(&store.dir, &key, proof)?;
            Ok(true)
        })
    }
}

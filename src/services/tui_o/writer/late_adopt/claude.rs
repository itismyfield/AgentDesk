use super::codex::prefix::Verdict;
use super::codex::{Taken, Takeover};
use crate::services::tui_o::writer::binding::BindingEvent;
use crate::services::tui_o::writer::host::HostIo;

pub(super) async fn attempt<I: HostIo>(
    takeover: &Takeover<'_, I>,
    events: &[BindingEvent],
    parent: u64,
) -> Option<Result<(), Taken>> {
    let (bound, _) = thread::plan(events, parent)?;
    Some(match thread::source(&bound.0) {
        Verdict::Eligible(prefix) => takeover.commit(0, &bound, &prefix).await,
        Verdict::Wait(detail) => Err(Taken::Retry(detail)),
        Verdict::Refuse(detail) => Err(Taken::Skip(detail)),
    })
}

pub mod thread {
    use sha2::{Digest, Sha256};
    use std::collections::HashSet;

    use crate::services::tui_o::cutover::claude_thread::protected_launch;
    use crate::services::tui_o::shadow::{
        SourceId,
        binding_reader::source_id_for,
        capture::{SourceCapture, same_file},
    };
    use crate::services::tui_o::store::{InitSource, spool::source_key};
    use crate::services::tui_o::writer::{
        adoption,
        binding::{BindingEvent, BindingRecord, BindingTarget},
        historical_hops,
        rotation::bound_source,
    };
    use crate::services::tui_prompt_dedupe::binding_events::{self as p5, claude_fold};

    use super::super::codex::prefix::{Prefix, Verdict};

    pub fn plan(
        events: &[BindingEvent],
        parent: u64,
    ) -> Option<((SourceId, u64), Vec<InitSource>)> {
        let (current, tmux) = adoption::current(events)?;
        let latest = events
            .iter()
            .rev()
            .find(|event| bound_source(event) == Some(&current))?;
        let resumes = claude_fold::read_thread_resumes(latest.channel_id).ok()?;
        let verified = claude_fold::verified_claude_sources(latest.channel_id).ok()?;
        let hops = historical_hops::fold(events, latest.seq);
        let mut sources = Vec::<InitSource>::new();
        let mut started = HashSet::new();
        let empty = hex::encode(Sha256::digest(b""));
        for event in events {
            let scope = protected_launch(event)
                .filter(|ctx| ctx.claude_thread_writer_parent() == Some(parent));
            if let Some(scope) = scope.as_ref()
                && let BindingRecord::Bound {
                    new:
                        BindingTarget::Pending {
                            payload_session_id,
                            payload_transcript_path,
                        },
                    ..
                } = &event.record
                && !verified_binding(&verified, event, None)
                && !(scope.missing_claude_transcript(payload_session_id, payload_transcript_path)
                    && events.iter().any(|next| {
                        next.supersedes_pending(event)
                            && protected_launch(next).is_some_and(|next_scope| {
                                next_scope.claude_thread_writer_parent() == Some(parent)
                                    && next_scope.provider_root == scope.provider_root
                            })
                            && verified_binding(&verified, next, Some(payload_session_id))
                    }))
            {
                return None;
            }
            let Some(source) = bound_source(event) else {
                continue;
            };
            let fresh = (scope.as_ref()).is_some_and(|scope| scope.launch_mode == "fresh")
                && started.insert(event.execution_nonce.as_str());
            let successor = sources.last().is_some_and(|previous| {
                hops.get(&source_key(&previous.source_id))
                    .is_some_and(|(_, hop)| {
                        hop.tmux_session.as_deref() == Some(event.tmux_session.as_str())
                            && same_file(&hop.source, source)
                    })
            });
            let resume = resumes.iter().find(|entry| {
                entry.parent == parent
                    && entry.tmux == event.tmux_session
                    && same_file(&entry.source, source)
            });
            if !fresh && !successor && resume.is_none() {
                continue;
            }
            // A same-file tmux resume need not produce a new P5 record.
            let confirmed = verified.iter().any(|proof| {
                claude_fold::names_source(proof, &event.tmux_session, source)
                    && (!(fresh || successor)
                        || proof.execution_nonce.as_deref() == Some(&event.execution_nonce))
            });
            if !confirmed {
                return None;
            }
            let (delivery_start, prefix_hash) = if fresh || successor {
                (0, empty.clone())
            } else {
                let resume = resume?;
                (resume.offset, resume.sha256.clone())
            };
            if let Some(old) = sources
                .iter_mut()
                .find(|old| same_file(&old.source_id, source))
            {
                if delivery_start < old.delivery_start {
                    old.delivery_start = delivery_start;
                    old.prefix_hash = prefix_hash;
                }
            } else {
                sources.push(InitSource {
                    source_id: source.clone(),
                    delivery_start,
                    prefix_hash,
                });
            }
        }
        if resumes.iter().any(|entry| {
            entry.parent == parent
                && entry.tmux == tmux
                && !sources
                    .iter()
                    .any(|source| same_file(&source.source_id, &entry.source))
        }) || !sources
            .last()
            .is_some_and(|source| same_file(&source.source_id, &current))
        {
            return None;
        }
        sources
            .windows(2)
            .all(|pair| {
                hops.get(&source_key(&pair[0].source_id))
                    .is_some_and(|(_, hop)| same_file(&hop.source, &pair[1].source_id))
            })
            .then_some(((current, latest.seq), sources))
    }

    fn verified_binding(
        proofs: &[p5::BindingEvent],
        event: &BindingEvent,
        previous_native: Option<&str>,
    ) -> bool {
        let BindingRecord::Bound { new, .. } = &event.record else {
            return false;
        };
        proofs.iter().any(|proof| {
            let (p5::BindingTarget::Source(source) | p5::BindingTarget::Resolved { source, .. }) =
                &proof.new
            else {
                return false;
            };
            proof.seq >= event.seq
                && proof.tmux_session == event.tmux_session
                && proof.execution_nonce.as_deref() == Some(&event.execution_nonce)
                && previous_native != Some(source.session_id.as_str())
                && match new {
                    BindingTarget::Pending {
                        payload_session_id,
                        payload_transcript_path,
                    } => {
                        source.session_id == *payload_session_id
                            && source.path == *payload_transcript_path
                    }
                    BindingTarget::Source(bound) => {
                        source.session_id == bound.session_id && same_file(source, bound)
                    }
                }
        })
    }

    pub(super) fn source(source: &SourceId) -> Verdict {
        match source_id_for(&source.session_id, &source.path) {
            Ok(actual) if same_file(&actual, source) => Verdict::Eligible(Prefix {
                len: 0,
                sha256: hex::encode(Sha256::digest(b"")),
                prompt_end: None,
            }),
            Ok(_) => Verdict::Refuse("the reserved transcript was replaced".into()),
            Err(error) => Verdict::Wait(format!("the reserved transcript is unavailable: {error}")),
        }
    }

    pub(in crate::services::tui_o::writer) fn verify(sources: &[InitSource]) -> Result<(), String> {
        for source in sources {
            SourceCapture::reopen(
                source.source_id.clone(),
                source.delivery_start,
                &source.prefix_hash,
            )
            .map_err(|error| error.to_string())?;
        }
        Ok(())
    }
}

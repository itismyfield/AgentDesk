use std::ops::Range;

use sha2::{Digest, Sha256};

use crate::db::turns::TerminalOutcome;
use crate::domain::message_split::split_with_source_ranges;
use crate::services::agy_acp::protocol::RecordedToolSpan;
use crate::services::cluster::intake_router_hook::owner_record::output::{Artifact, Origin};
use crate::services::tui_o::store::agy_delivery::{Hash, PlanStamp, Stage, State, TurnKey};
pub use crate::services::tui_o::store::agy_delivery::{Recorded, Seal, Terminal, hash};
use crate::services::tui_o::store::{StoreError, damage};
use crate::services::turn_summary_line::{self, FAILED_MARK, INTERRUPTED_MARK};
use crate::utils::format::is_no_reply_only;

#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    pub accepted_ms: Option<i64>,
    pub key: TurnKey,
    pub last_seq: u64,
    pub fingerprint: Hash,
    legacy_fingerprint: Hash,
    recorded: Recorded,
    pub body: Vec<Piece>,
    pub footer: Piece,
}

pub const FAILED_FOOTER: &str = "-# Antigravity 실행 실패";
pub const DONE_FOOTER: &str = "-# 완료";
pub const DONE_SPLIT_VERSION: u32 = 2;
pub const LOST_NOTICE: &str = "이전 대화를 이어 가지 못했어요. 필요한 내용을 다시 알려 주세요.";
pub const STEERING_NOTICE: &str =
    "작업 중에 보낸 글을 모두 처리하지 못했어요. 빠진 글만 다시 보내 주세요.";
pub const UNREAD_NOTICE: &str =
    "답변 중에 넣은 글이 읽혔는지 확인되지 않았어요. 필요하면 다시 보내 주세요.";
pub const UNCONFIRMED_NOTICE: &str = "보낸 글이 전달됐는지 확인하지 못했어요.";

#[derive(Debug, PartialEq, Eq)]
pub struct Piece {
    pub title: Option<&'static str>,
    pub attachment: Option<(String, Vec<u8>)>,
    pub source: Range<usize>,
    pub payload: String,
    pub nonce: String,
    pub payload_hash: Hash,
    pub output_origin: Option<Artifact>,
    pub reply_to: Option<u64>,
}

fn shows_failure(footer: &str) -> bool {
    let line = footer.lines().next().unwrap_or_default();
    line == INTERRUPTED_MARK
        || line.starts_with("-# ⚠️ 오류")
        || line.starts_with(FAILED_MARK)
        || line.ends_with(" 실행 실패")
}

fn shows_stop(footer: &str) -> bool {
    footer.starts_with("-# ⏹ 중단")
        || footer.starts_with("-# 중단했습니다")
        || footer.starts_with("답변을 멈췄어요. 실행 중이던 명령은")
        || footer.starts_with("답변을 멈췄어요. 따로 하실 일은 없어요.")
}

impl Plan {
    #[cfg(all(unix, any(test, feature = "test-support")))]
    pub fn derive(seal: Seal, output_origin: Option<&Origin>) -> Result<Self, &'static str> {
        Self::record(seal, output_origin, None, None)
    }

    pub fn restore(state: &State) -> Result<Self, StoreError> {
        let (seal, recorded) = state.recorded_source()?;
        let plan = Plan::record_with_display(
            seal,
            recorded.output_origin.as_ref(),
            recorded.footer.clone(),
            recorded.usage,
            recorded.display.clone(),
        )
        .and_then(|plan| {
            plan.with_metadata(
                recorded.model.clone(),
                recorded.tool_spans.clone(),
                recorded.thoughts.clone(),
                recorded.final_start,
                recorded.permission_timeout,
                recorded.answer_retried,
                recorded.answered_inputs.clone(),
            )
        })
        .map_err(damage)?;
        state.validate_plan(plan.stamp())?;
        Ok(plan)
    }

    pub fn delivered(state: &State) -> bool {
        state.is_terminal()
            && (state.ended != Some(Stage::Complete) || Self::restore(state).is_ok())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn sealed_answer_for_test(
        root: &std::path::Path,
        lease: super::TurnLease,
        execution: uuid::Uuid,
        body: &str,
    ) -> Self {
        let plan = Self::record(
            Seal {
                key: lease.key,
                last_seq: 2,
                steered: Vec::new(),
                terminal: Terminal::Done {
                    conversation: execution,
                    sha256: hash(body),
                    body: body.into(),
                    split_version: DONE_SPLIT_VERSION,
                    posted: 0,
                },
            },
            None,
            Some(DONE_FOOTER.into()),
            None,
        )
        .unwrap();
        crate::services::tui_o::store::agy_delivery::Journal::live_for(
            root,
            lease,
            (execution, &[], None),
            None,
            Some("antigravity"),
        )
        .unwrap()
        .seal(plan.stamp())
        .unwrap();
        plan
    }

    pub fn done_body(&self) -> Option<&str> {
        match &self.recorded.terminal {
            Terminal::Done { body, .. } => Some(body.as_str()),
            Terminal::Failed => None,
        }
    }

    pub fn outcome(&self) -> TerminalOutcome {
        let footer = self.footer.payload.as_str();
        match &self.recorded.terminal {
            Terminal::Done { .. } if shows_stop(footer) => TerminalOutcome::Cancelled,
            Terminal::Done { .. } if !shows_failure(footer) => TerminalOutcome::Completed,
            _ => TerminalOutcome::Failed,
        }
    }

    pub fn stamp(&self) -> PlanStamp<'_> {
        PlanStamp {
            accepted: self
                .accepted_ms
                .and_then(chrono::DateTime::from_timestamp_millis),
            key: self.key,
            fingerprint: self.fingerprint,
            legacy_fingerprint: self.legacy_fingerprint,
            recorded: &self.recorded,
            version: match self.recorded.terminal {
                _ if !self.recorded.thoughts.is_empty()
                    || self.recorded.tool_spans.iter().any(|s| s.ordinal.is_some()) =>
                {
                    9
                }
                _ if self.recorded.tool_spans.iter().any(|s| s.exec_ms.is_some()) => 8,
                _ if !self.recorded.tool_spans.is_empty() => 7,
                Terminal::Done { posted: 1.., .. } => 6,
                _ if self.recorded.footer.is_some() => 5,
                _ => 3,
            },
            last_seq: self.last_seq,
            pieces: self.body.len(),
        }
    }

    pub fn record(
        seal: Seal,
        output_origin: Option<&Origin>,
        recorded_footer: Option<String>,
        usage: Option<crate::db::turns::TurnTokenUsage>,
    ) -> Result<Self, &'static str> {
        Self::record_with_display(seal, output_origin, recorded_footer, usage, None)
    }

    pub fn record_with_display(
        seal: Seal,
        output_origin: Option<&Origin>,
        recorded_footer: Option<String>,
        usage: Option<crate::db::turns::TurnTokenUsage>,
        mut display: Option<String>,
    ) -> Result<Self, &'static str> {
        let unsent = seal.last_seq == 0
            && matches!(&seal.terminal, Terminal::Failed)
            && recorded_footer
                .as_deref()
                .is_some_and(|footer| footer.is_empty() || shows_failure(footer));
        if seal.key.nonce.is_nil() || (seal.last_seq == 0 && !unsent) {
            return Err("invalid agy seal identity");
        }
        if seal.steered.windows(2).any(|ids| ids[0] >= ids[1])
            || seal
                .steered
                .iter()
                .any(|id| *id == 0 || *id == seal.key.id.get())
        {
            return Err("invalid agy steering membership");
        }
        let mut fingerprint = Sha256::new();
        for id in &seal.steered {
            fingerprint.update(id.to_be_bytes());
        }
        fingerprint.update(seal.last_seq.to_be_bytes());
        let silent = recorded_footer.as_deref() == Some("")
            && (unsent
                || !crate::services::tui_input::input_key::is_discord_key(seal.key.id.get())
                    && matches!(&seal.terminal, Terminal::Done { body, split_version: DONE_SPLIT_VERSION, .. } if body.is_empty()));
        let (body, posted, footer) = match &seal.terminal {
            Terminal::Done {
                conversation,
                body,
                sha256,
                split_version: version @ (1 | DONE_SPLIT_VERSION),
                posted,
            } if !conversation.is_nil()
                && (silent || !body.trim().is_empty())
                && hash(body) == *sha256 =>
            {
                fingerprint.update([*version as u8]);
                fingerprint.update(conversation.as_bytes());
                fingerprint.update(sha256);
                let rest = body.get(*posted..).ok_or("invalid agy posted offset")?;
                let pieces = if *version == DONE_SPLIT_VERSION
                    && (rest.trim().is_empty() || is_no_reply_only(rest))
                {
                    Vec::new()
                } else {
                    split_with_source_ranges(rest)
                };
                (pieces, *posted, DONE_FOOTER)
            }
            Terminal::Done { .. } => return Err("invalid or unsupported agy Done"),
            Terminal::Failed => (Vec::new(), 0, FAILED_FOOTER),
        };
        let footer_text = match recorded_footer.as_deref() {
            Some(text)
                if (unsent
                    || matches!(&seal.terminal, Terminal::Done { .. })
                    || shows_failure(text))
                    && (silent || !text.trim().is_empty())
                    && text.encode_utf16().count() <= 2000 =>
            {
                text
            }
            Some(_) => return Err("invalid agy footer"),
            None => footer,
        };
        let mut identity = Sha256::new();
        identity.update(b"agy-delivery-v1");
        identity.update(seal.key.destination.get().to_be_bytes());
        identity.update(seal.key.id.get().to_be_bytes());
        identity.update(seal.key.nonce.as_bytes());

        let terminal: Hash = fingerprint.finalize().into();
        identity.update(terminal);
        let mut body: Vec<_> = body
            .into_iter()
            .enumerate()
            .map(|(index, (payload, range))| {
                let mut key = identity.clone();
                key.update((index as u64).to_be_bytes());
                let source = posted + range.start..posted + range.end;
                let mut piece = Piece::new(key, source, payload, output_origin);
                if posted == 0 && index == 0 {
                    piece.reply_to = seal.key.discord_message();
                }
                piece
            })
            .collect();
        let footer_key = identity.clone().chain_update(b"footer");
        let mut footer = Piece::new(footer_key, 0..0, footer_text.into(), output_origin);
        use crate::services::agy_acp::relay::launch::Screen;
        let model = turn_summary_line::CLAUDE_MODEL_NOTICE;
        let lines = || footer_text.lines().skip(1);
        let notices = || lines().filter_map(|line| line.strip_prefix("-# "));
        let old = "전달됐는지 확인하지 못했어요.";
        let delivery = [old, UNCONFIRMED_NOTICE, STEERING_NOTICE, UNREAD_NOTICE];
        let lost = "이전 대화를 잇지 못했어요. 필요한 내용을 다시 알려 주세요.";
        let restored = |s: &str| {
            [LOST_NOTICE, lost, "최근 대화 "]
                .iter()
                .any(|prefix| s.starts_with(*prefix))
        };
        let original = seal
            .key
            .discord_message()
            .filter(|_| seal.steered.is_empty());
        let interrupted = footer_text.lines().next() == Some(INTERRUPTED_MARK);
        footer.title = match () {
            _ if shows_stop(footer_text)
                || interrupted && original.is_none()
                || lines().any(Screen::is_interruption) =>
            {
                Some(turn_summary_line::INTERRUPTED_TITLE)
            }
            _ if shows_failure(footer_text) && lines().any(|s| s == model) => Some("모델 확인"),
            _ if shows_failure(footer_text) => Some("답변 확인"),
            _ if notices().any(|s| delivery.contains(&s)) => Some("전달 확인"),
            _ if notices().any(restored) => Some(turn_summary_line::NEW_CHAT_TITLE),
            _ => None,
        };
        if footer.title == Some("모델 확인") || interrupted {
            footer.reply_to = original;
        } else if footer.title == Some("답변 확인") && original.is_some() {
            use crate::domain::provider_error::FailureCause::*;
            use crate::services::turn_summary_line::failure_notice;
            if [Limit, Model, Authentication, Connection, Other]
                .into_iter()
                .any(|cause| {
                    let notice = failure_notice(cause, None);
                    notice
                        .lines()
                        .next()
                        .is_some_and(|summary| lines().any(|line| line.starts_with(summary)))
                })
            {
                footer.reply_to = original;
            }
        }

        let mut fingerprint = Sha256::new();
        fingerprint.update(terminal);
        for piece in body.iter().chain(std::iter::once(&footer)) {
            fingerprint.update((piece.source.end as u64).to_be_bytes());
            fingerprint.update(piece.payload_hash);
        }
        let legacy_fingerprint: Hash = fingerprint.finalize().into();
        if let Some(text) = &display {
            let shown = split_with_source_ranges(text);
            if !body.is_empty() && body.len() == shown.len() {
                for (piece, (payload, _)) in body.iter_mut().zip(shown) {
                    piece.payload_hash = hash(&payload);
                    piece.output_origin = output_origin.map(|origin| origin.seal(&payload));
                    piece.payload = payload;
                }
            } else {
                display = None;
            }
        }
        identity.update(if recorded_footer.is_some() {
            b"journal-v4"
        } else {
            b"journal-v3"
        });
        identity.update(legacy_fingerprint);
        identity.update(serde_json::to_vec(&output_origin).map_err(|_| "invalid agy origin")?);
        if let Some(usage) = usage {
            identity.update(b"agy-usage-v1");
            for count in [
                usage.input_tokens,
                usage.cache_create_tokens,
                usage.cache_read_tokens,
                usage.output_tokens,
            ] {
                identity.update(count.to_be_bytes());
            }
        }
        Ok(Self {
            accepted_ms: None,
            key: seal.key,
            last_seq: seal.last_seq,
            fingerprint: identity.finalize().into(),
            legacy_fingerprint,
            recorded: Recorded {
                display,
                steered: seal.steered,
                answered_inputs: Vec::new(),
                terminal: seal.terminal,
                output_origin: output_origin.cloned(),
                footer: recorded_footer,
                usage,
                model: None,
                tool_spans: Vec::new(),
                thoughts: Vec::new(),
                final_start: None,
                permission_timeout: false,
                answer_retried: false,
            },
            body,
            footer,
        })
    }

    pub fn with_metadata(
        mut self,
        model: Option<String>,
        tool_spans: Vec<RecordedToolSpan>,
        thoughts: Vec<usize>,
        final_start: Option<usize>,
        permission_timeout: bool,
        answer_retried: bool,
        answered_inputs: Vec<u64>,
    ) -> Result<Self, &'static str> {
        if !answered_inputs.is_empty() {
            if answered_inputs.windows(2).any(|pair| pair[0] >= pair[1])
                || answered_inputs.iter().any(|id| {
                    *id != self.key.id.get() && self.recorded.steered.binary_search(id).is_err()
                })
            {
                return Err("invalid agy answered inputs");
            }
            let mut identity = Sha256::new();
            identity.update(self.fingerprint);
            identity.update(b"agy-answered-inputs-v1");
            for id in &answered_inputs {
                identity.update(id.to_be_bytes());
            }
            self.fingerprint = identity.finalize().into();
            self.recorded.answered_inputs = answered_inputs;
        }
        if let Some(model) = &model {
            let mut identity = Sha256::new();
            identity.update(self.fingerprint);
            identity.update(b"agy-model-v1");
            identity.update(model);
            self.fingerprint = identity.finalize().into();
        }
        if !tool_spans.is_empty() {
            let mut identity = Sha256::new();
            identity.update(self.fingerprint);
            identity.update(b"agy-tool-spans-v1");
            identity.update(serde_json::to_vec(&tool_spans).map_err(|_| "invalid agy tool spans")?);
            self.fingerprint = identity.finalize().into();
        }
        if !thoughts.is_empty() {
            let mut identity = Sha256::new();
            identity.update(self.fingerprint);
            identity.update(b"agy-thoughts-v1");
            for &ordinal in &thoughts {
                identity.update((ordinal as u64).to_be_bytes());
            }
            self.fingerprint = identity.finalize().into();
        }
        if let Some(start) = final_start {
            if !self
                .done_body()
                .is_some_and(|body| body.is_char_boundary(start))
            {
                return Err("invalid final answer offset");
            }
            let mut identity = Sha256::new();
            identity.update(self.fingerprint);
            identity.update(b"agy-final-start-v1");
            identity.update((start as u64).to_be_bytes());
            self.fingerprint = identity.finalize().into();
        }
        if permission_timeout {
            let mut identity = Sha256::new();
            identity.update(self.fingerprint);
            identity.update(b"agy-permission-timeout-v1");
            self.fingerprint = identity.finalize().into();
        }
        if answer_retried {
            let mut identity = Sha256::new();
            identity.update(self.fingerprint);
            identity.update(b"agy-answer-retried-v1");
            self.fingerprint = identity.finalize().into();
        }
        self.recorded.permission_timeout = permission_timeout;
        self.recorded.answer_retried = answer_retried;
        self.recorded.final_start = final_start;
        self.recorded.thoughts = thoughts;
        self.recorded.model = model;
        self.recorded.tool_spans = tool_spans;
        Ok(self)
    }
}

impl Piece {
    pub fn new(
        key: Sha256,
        source: Range<usize>,
        payload: String,
        origin: Option<&Origin>,
    ) -> Self {
        let key = format!("{:x}", key.finalize());
        Self {
            title: None,
            attachment: None,
            source,
            payload_hash: hash(&payload),
            output_origin: origin.map(|origin| origin.seal(&payload)),
            payload,
            nonce: format!("agy:{}", &key[..21]),
            reply_to: None,
        }
    }
}

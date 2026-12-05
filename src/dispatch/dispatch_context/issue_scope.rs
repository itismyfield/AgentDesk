use sqlx::PgPool;

use crate::services::git::GitCommand;

use super::{TRACE_TARGET, load_card_issue_repo_pg, resolve_card_repo_dir_with_context_pg};

/// Words that immediately precede a `#N` reference in a *back-reference*
/// context — i.e. the commit subject is pointing AT issue N rather than
/// claiming ownership of it. Matched case-insensitively against the token
/// immediately before `#N`.
///
/// Important: we deliberately do NOT include GitHub "closing" verbs such as
/// `fixes`, `closes`, `resolves`, `fix`, `close`, `resolve` — those *are*
/// ownership claims (they cause GitHub to close the issue on merge), so a
/// subject like `Fix #523 in path/to/file` must continue to validate. The
/// list below is restricted to verbs/abbreviations that exclusively signal
/// a back-reference relationship.
const BACK_REFERENCE_VERBS: &[&str] = &[
    "refs",
    "ref",
    "reverts",
    "revert",
    "re",
    "see",
    "cf",
    "related",
    "relates",
    "cross-ref",
    "cross-refs",
    "follow-up",
    "followup",
];

/// Extract the lowercase word token preceding byte offset `end_pos` in
/// `subject`, skipping any intervening whitespace and ASCII punctuation.
/// Returns `None` only when the preceding context contains no word
/// characters at all (i.e. the reference is effectively the first
/// meaningful token in the subject).
///
/// Why skip punctuation: real commits use forms like `cf. #523`,
/// `refs: #523`, and `see (#523)` where the back-reference verb is
/// separated from the reference by punctuation. Treating punctuation as a
/// hard boundary would silently re-admit those subjects as ownership
/// claims — exactly the false-positive Codex flagged in round-4 review of
/// #2372.
fn word_token_before(subject: &str, end_pos: usize) -> Option<String> {
    let bytes = subject.as_bytes();
    // Walk backwards over non-word characters (whitespace + ASCII
    // punctuation, including `(`, `[`, `:`, `.`, `,`, `;`, `—`, etc.).
    let mut end = end_pos;
    while end > 0 {
        let ch = bytes[end - 1];
        if ch.is_ascii_alphanumeric() || ch == b'-' || ch == b'_' {
            break;
        }
        end -= 1;
    }
    if end == 0 {
        return None;
    }
    // Walk backwards over word characters (alnum, `-`, `_`).
    let mut start = end;
    while start > 0 {
        let ch = bytes[start - 1];
        if ch.is_ascii_alphanumeric() || ch == b'-' || ch == b'_' {
            start -= 1;
        } else {
            break;
        }
    }
    if start == end {
        return None;
    }
    Some(subject[start..end].to_ascii_lowercase())
}

/// Returns `true` when the word token preceding `pos` (skipping whitespace
/// and punctuation) is a known back-reference verb. Used both for raw
/// `#N` occurrences and for parenthesised forms — e.g. `see (#N)` must be
/// rejected because the verb sits before the opening `(`.
fn preceded_by_back_reference_verb(subject: &str, pos: usize) -> bool {
    match word_token_before(subject, pos) {
        Some(prev) => BACK_REFERENCE_VERBS.iter().any(|v| *v == prev),
        None => false,
    }
}

/// Check whether a commit message references the given card's GitHub issue number.
///
/// Used to cross-validate dispatch-history commits so a poisoned `reviewed_commit`
/// from an unrelated issue cannot propagate through review→rework cycles (#269).
///
/// Returns `false` (reject → fallback) when verification is impossible (repo dir
/// missing, git unreachable, commit not locally available). This fail-closed
/// design ensures the fallback chain always reaches `resolve_card_worktree()` or
/// `resolve_card_issue_commit_target()` when the dispatch-history commit can't
/// be confirmed as belonging to this issue.
///
/// Accepted forms (the patterns AgentDesk itself generates / observes — locked
/// in by `commit_subject_references_issue_*` tests):
///   - `#N <subject>`              — leading hash reference (project convention)
///   - `[#N] <subject>` / `(#N) <subject>` — bracketed/parenthesised leading reference
///   - `(#N)` at the end of subject — squash-merge suffix (e.g. `feat: bar (#N)`)
///   - Single-reference subjects where the only `#N` in the subject is NOT
///     preceded by a back-reference verb. Covers the natural history-style
///     `Harden auto-queue phase gate repair #2211` (description ends with
///     `#N`) and `Fix #523 in path/to/file` (leading closing verb).
///
/// Rejected — multi-reference subjects where N is not in a canonical position,
/// and single-reference subjects where the `#N` token is immediately preceded
/// by a back-reference verb (`refs`, `reverts`, `see`, `cf`, …) — see
/// `BACK_REFERENCE_VERBS`. Issue #2372 (Codex follow-up to #2200 sub-fix 2):
/// the previous variant allowed `refs #N` / `reverts #N` to pass because the
/// stricter canonical-position check only ran when a competing reference
/// existed; this version distinguishes ownership descriptions from explicit
/// back-references regardless of how many `#N` tokens are present.
pub(super) fn commit_subject_references_issue(subject: &str, issue_number: i64) -> bool {
    let needle = format!("#{issue_number}");
    // Collect all delimiter-bounded `#<digits>` references in the subject
    // along with the byte offsets of every match of our needle so we can
    // inspect the immediately-preceding token for back-reference verbs.
    let mut all_refs: Vec<&str> = Vec::new();
    let mut needle_positions: Vec<usize> = Vec::new();
    let bytes = subject.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'#' {
            let before_ok = if i == 0 {
                true
            } else {
                let prev = bytes[i - 1];
                !prev.is_ascii_alphanumeric() && prev != b'_'
            };
            let digits_start = i + 1;
            let mut j = digits_start;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if before_ok && j > digits_start {
                let after_ok = if j == bytes.len() {
                    true
                } else {
                    let next = bytes[j];
                    !next.is_ascii_alphanumeric() && next != b'_'
                };
                if after_ok {
                    let token = &subject[i..j];
                    all_refs.push(token);
                    if token == needle {
                        needle_positions.push(i);
                    }
                }
            }
            i = j.max(i + 1);
        } else {
            i += 1;
        }
    }
    if needle_positions.is_empty() {
        return false;
    }

    let competing_ref = all_refs.iter().any(|r| *r != needle);
    let trimmed = subject.trim();
    let canonical_squash = format!("({})", needle);

    // Canonical leading reference: trimmed subject starts with `#N`
    // directly followed by a non-word character (or end-of-string).
    let canonical_leading = if let Some(rest) = trimmed.strip_prefix(&needle) {
        rest.chars()
            .next()
            .map(|ch| !ch.is_ascii_alphanumeric() && ch != '_')
            .unwrap_or(true)
    } else {
        false
    };
    // Canonical bracketed leading reference: `[#N]` or `(#N)` at the start
    // of the trimmed subject. We require the immediately preceding context
    // (in the *full* subject, not trimmed) to not be a back-reference verb
    // — otherwise `see (#523)` and similar would slip through this branch.
    let leading_bracket_pos = if trimmed.starts_with(&format!("[{}]", needle)) {
        subject.find(&format!("[{}]", needle))
    } else if trimmed.starts_with(&canonical_squash) {
        subject.find(&canonical_squash)
    } else {
        None
    };
    let canonical_brackets = match leading_bracket_pos {
        Some(pos) => !preceded_by_back_reference_verb(subject, pos),
        None => false,
    };
    // Canonical trailing-squash reference: subject ends with `(#N)`. This
    // is the GitHub squash-merge form — but ONLY when the preceding word
    // is not a back-reference verb. `see (#N)` / `cf (#N)` / `refs (#N)`
    // are back-references and must be rejected (Codex round-4 finding).
    let canonical_trailing_squash = if trimmed.ends_with(&canonical_squash) {
        let suffix_pos = subject.rfind(&canonical_squash).unwrap_or(0);
        !preceded_by_back_reference_verb(subject, suffix_pos)
    } else {
        false
    };
    if canonical_leading || canonical_brackets || canonical_trailing_squash {
        return true;
    }

    // Non-canonical position with competing references → reject as ambiguous.
    if competing_ref {
        return false;
    }

    // Single-reference, non-canonical position: accept iff the word token
    // preceding `#N` (skipping whitespace + punctuation) is not a known
    // back-reference verb. Covers `cf. #N` / `refs: #N` / `see — #N` and
    // similar punctuated forms (Codex round-4 finding for #2372).
    for pos in &needle_positions {
        if preceded_by_back_reference_verb(subject, *pos) {
            continue;
        }
        return true;
    }
    false
}

/// #2341 / #2200 sub-3 (carried forward from PR #2336 HIGH 1): tri-state
/// scope verification. The bool helper above collapses three distinct
/// outcomes into a single `false`, which is safe for the in-scope dispute
/// path (where `false` means "fall back to a stricter check") but unsafe for
/// the out-of-scope close path — there, `false` was being treated as "proven
/// out-of-scope, allow close". The `Unknown` arm covers transient repo/git
/// failures, missing repo_dir, and unreachable commits. Out-of-scope close
/// must fail-closed on `Unknown`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeCheck {
    /// The commit's subject references this card's issue number, or no
    /// issue number is recorded for the card (historical default-true).
    InScope,
    /// The commit was successfully inspected and its subject does NOT
    /// reference this card's issue. The only outcome that affirmatively
    /// proves out-of-scope.
    OutOfScope,
    /// Scope verification could not complete (repo dir unavailable, git log
    /// failed, commit not reachable, etc.). Callers on the out-of-scope
    /// close path MUST treat this as a refusal.
    Unknown,
}

pub async fn commit_belongs_to_card_issue_pg(
    pool: &PgPool,
    card_id: &str,
    commit_sha: &str,
    target_repo: Option<&str>,
) -> bool {
    let issue_number = load_card_issue_repo_pg(pool, card_id)
        .await
        .and_then(|(issue_number, _)| issue_number);
    let Some(issue_number) = issue_number else {
        return true;
    };
    let repo_dir_result =
        match crate::services::platform::shell::resolve_repo_dir_for_target(target_repo) {
            Ok(value) => Ok(value),
            Err(_) => resolve_card_repo_dir_with_context_pg(
                pool,
                card_id,
                None,
                "validate reviewed commit",
            )
            .await
            .map_err(|e| e.to_string()),
        };
    let repo_dir = match repo_dir_result {
        Ok(Some(repo_dir)) => repo_dir,
        Ok(None) => {
            tracing::warn!(
                target: TRACE_TARGET,
                "[dispatch] commit_belongs_to_card_issue: repo dir unavailable for card {} — rejecting to fallback",
                card_id
            );
            return false;
        }
        Err(err) => {
            tracing::warn!(
                target: TRACE_TARGET,
                "[dispatch] commit_belongs_to_card_issue: {} — rejecting to fallback",
                err
            );
            return false;
        }
    };
    let output = match GitCommand::new()
        .repo(&repo_dir)
        .args(["log", "--format=%s", "-n", "1", commit_sha])
        .run_output()
    {
        Ok(output) => output,
        Err(err) if err.status_code().is_some() => {
            tracing::warn!(
                target: TRACE_TARGET,
                "[dispatch] commit_belongs_to_card_issue: commit {} not reachable: {} — rejecting to fallback",
                &commit_sha[..8.min(commit_sha.len())],
                err
            );
            return false;
        }
        Err(err) => {
            tracing::warn!(
                target: TRACE_TARGET,
                "[dispatch] commit_belongs_to_card_issue: git log failed: {} — rejecting to fallback",
                err
            );
            return false;
        }
    };
    let subject = String::from_utf8_lossy(&output.stdout);
    commit_subject_references_issue(&subject, issue_number)
}

/// #2341 / #2200 sub-3 (carried forward from PR #2336 HIGH 1): tri-state
/// scope verification (Postgres). Caller on the out-of-scope close path MUST
/// treat `Unknown` as a refusal (503) — a transient repo/git failure must
/// never terminalize a card.
pub async fn commit_belongs_to_card_issue_pg_tri(
    pool: &PgPool,
    card_id: &str,
    commit_sha: &str,
    target_repo: Option<&str>,
) -> ScopeCheck {
    let issue_number = load_card_issue_repo_pg(pool, card_id)
        .await
        .and_then(|(issue_number, _)| issue_number);
    let Some(issue_number) = issue_number else {
        // Preserve historical semantic: no issue to verify against → InScope
        // (the bool helper returns true here). We cannot affirm out-of-scope
        // without an issue number to compare against.
        return ScopeCheck::InScope;
    };
    let repo_dir_result =
        match crate::services::platform::shell::resolve_repo_dir_for_target(target_repo) {
            Ok(value) => Ok(value),
            Err(_) => resolve_card_repo_dir_with_context_pg(
                pool,
                card_id,
                None,
                "validate reviewed commit",
            )
            .await
            .map_err(|e| e.to_string()),
        };
    let repo_dir = match repo_dir_result {
        Ok(Some(repo_dir)) => repo_dir,
        Ok(None) => {
            tracing::warn!(
                target: TRACE_TARGET,
                "[dispatch] commit_belongs_to_card_issue_tri: repo dir unavailable for card {} — Unknown",
                card_id
            );
            return ScopeCheck::Unknown;
        }
        Err(err) => {
            tracing::warn!(
                target: TRACE_TARGET,
                "[dispatch] commit_belongs_to_card_issue_tri: {} — Unknown",
                err
            );
            return ScopeCheck::Unknown;
        }
    };
    let output = match GitCommand::new()
        .repo(&repo_dir)
        .args(["log", "--format=%s", "-n", "1", commit_sha])
        .run_output()
    {
        Ok(output) => output,
        Err(err) if err.status_code().is_some() => {
            tracing::warn!(
                target: TRACE_TARGET,
                "[dispatch] commit_belongs_to_card_issue_tri: commit {} not reachable: {} — Unknown",
                &commit_sha[..8.min(commit_sha.len())],
                err
            );
            return ScopeCheck::Unknown;
        }
        Err(err) => {
            tracing::warn!(
                target: TRACE_TARGET,
                "[dispatch] commit_belongs_to_card_issue_tri: git log failed: {} — Unknown",
                err
            );
            return ScopeCheck::Unknown;
        }
    };
    let subject = String::from_utf8_lossy(&output.stdout);
    if commit_subject_references_issue(&subject, issue_number) {
        ScopeCheck::InScope
    } else {
        ScopeCheck::OutOfScope
    }
}

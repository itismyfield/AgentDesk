# Session webhook dispatch link

Code revision `abc48e0f2aae7754132681a1fd5d4e62b03d0767` · Refs #8582

TLC 1.7.4 explored 120 distinct states and found no violations of
`RejectedReportsPreserveLink`, `UnsafeReportHasNoEffects`, or
`AcceptedOutcomeMatchesReport`. The [chart](session-webhook-dispatch.chart.mmd)
projects the [model](SessionWebhookDispatch.tla) onto the presence of a link.
Each report is atomic in the model. The implementation locks the target session
before comparing dispatches. The modeled effect flag means that the dispatch
and nonce checks permit publication. Actual queue activation also requires an
eligible status and agent, and the existing retired-session fence still applies.

## Transitions

| Model action | Webhook behavior | Code |
| --- | --- | --- |
| `EmptyLink` | A report with an ID can establish the link. A missing row is inserted with the link only for live session statuses. | `src/db/dispatched_sessions/hook_update.rs:71`, `:153`, `src/db/dispatched_sessions/canonical_identity.rs:874`, `:905` |
| `SameDispatch` | A report naming the linked dispatch follows the existing status update. A valid nonce-fenced idle or waiting report keeps the link. | `src/db/dispatched_sessions/hook_update.rs:71`, `:153`, `:179` |
| `NewerDispatch` | Compare the two rows by card and `created_at`. A strictly newer dispatch on the same card may replace the link. | `src/db/dispatched_sessions/hook_update.rs:85`, `:98`, `:153` |
| `IgnoreReport` | An older, tied, foreign-card, or unverifiable report leaves the whole row and alias unchanged. This covers both active and ending reports. The service acknowledges the report without publishing status or activating the queue. | `src/services/dispatched_sessions/hook.rs:42`, `:120`, `src/db/dispatched_sessions/hook_update.rs:25`, `:98` |
| `Metadata` | A live metadata report with no dispatch ID preserves the link. | `src/db/dispatched_sessions/hook_update.rs:19`, `:153` |
| `Disconnect` | An accepted `disconnected` or `aborted` report clears the link. A disconnect or abort without an ID retains its existing session-level behavior. | `src/db/dispatched_sessions/hook_update.rs:153`, `src/db/dispatched_sessions/canonical_identity.rs:905` |
| `WrongNonce` | A failed nonce check returns an ownership conflict before any row write, including when the report names an older dispatch. | `src/db/dispatched_sessions/canonical_identity.rs:211`, `src/db/dispatched_sessions/key_promotion.rs:152`, `src/db/dispatched_sessions/hook_update.rs:78`, `:179` |

## Webhook entry points

All POST variants enter via `src/server/routes/domains/runtime.rs:64` →
`src/server/routes/dispatched_sessions.rs:26` →
`src/services/dispatched_sessions/hook.rs:241`. The common PG transaction resolves
and locks the exact identity, alias, or canonical row at
`src/db/dispatched_sessions/canonical_identity.rs:255` and calls the shared guard at
`:305`.

| POST variant | Selection | PG entry point |
| --- | --- | --- |
| Ordinary | Canonical identity fields present and no `expected_turn_nonce`. | `src/services/dispatched_sessions/hook.rs:111` → `src/db/dispatched_sessions/canonical_identity.rs:198` |
| Legacy | Identity fields omitted and no `expected_turn_nonce`. | `src/services/dispatched_sessions/hook.rs:111` → `src/db/dispatched_sessions/canonical_identity.rs:198` → `:349`. The direct DB compatibility wrapper at `src/db/dispatched_sessions.rs:1852` also enters at `:349` in `canonical_identity.rs`. |
| Nonce-fenced completion | `expected_turn_nonce` supplied, with canonical identity fields optional. Accepted statuses are `idle`, `awaiting_bg`, and `awaiting_user`. | `src/services/dispatched_sessions/hook.rs:104` → `src/db/dispatched_sessions/canonical_identity.rs:211` → `src/db/dispatched_sessions/hook_update.rs:78` and `:179`. |

The category ① PG regression at
`src/db/dispatched_sessions/key_promotion_pg_tests.rs:41` runs against the
three persistence entry points in one isolated database. At the pre-fix revision
`ba6f694a8b5257520225c9ca985cfd8dd4f0007b`, the test reached the PG assertion and
found D1 linked after its delayed active report. The expected row still linked D2.

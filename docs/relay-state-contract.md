# Relay State Contract

This document records the rules that keep the Discord relay from losing a
message, sending it twice, or leaving a channel busy after its turn ended.

The old relay body — the turn bridge, the in-flight row store, the live bridge,
the pane watchers and the session relay sink — was removed in #7651. The rules
that only described it (I1–I7, I9–I12 and I16–I19) ended with it, and so did the
Task #32 target table, which listed gaps of that design. The
[last version that contains them](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/docs/relay-state-contract.md)
is history, not a runbook. Retired numbers are never reused, so an old issue or
commit that cites one still means the rule it cited.

What replaced the old relay:

| State | Owner today | Rules |
|---|---|---|
| Which turn holds a channel | the channel mailbox actor (`turn_orchestrator`) | I8, I20, I21 |
| The end of a turn | the exact captured mailbox release, or the native settlement for a turn the native input owner holds | I22, I26 |
| The next request to Discord for a channel | the channel's delivery lease | I23 |
| What was posted for a piece of an answer | the writer's ledger under `o_store` | I24 |
| Who may post a channel's answers | the output cutover | I25 |
| What was answered, across restarts and nodes | the PostgreSQL turn receipts | I26, I27 |

Each rule below lists:
- the **definition site** (where the value is owned),
- the **producer sites** (who changes it),
- the **consumer sites** (who acts on it),
- the **violation surface** (what a regression looks like in production),
- the **enforcement** (the test, or the key passed to
  `crate::services::observability::record_invariant_check`).

A regression here is a missing or doubled reply for a user, so keep the checks
loud instead of silent.

The persistence and node ownership of these values is classified in
[`relay-live-state-taxonomy.md`](relay-live-state-taxonomy.md). A durable file is
local to its host unless a PostgreSQL-backed rule says otherwise.

## Coverage claims are gated on the production entrypoint

"No production caller means no completion credit" is a **blocking** acceptance
gate, not advice. A coverage claim that does not reach the production entrypoint
earns nothing, and a review that finds one rejects the claim instead of filing a
follow-up.

**What it blocks is the CLAIM, not the pull request.** A failed judgment
withholds completion credit and is not a merge veto. A PR that lands a helper
plus its unit tests and leaves the consumer to a sibling PR is not in violation;
it simply claims nothing, so no scaffolding exemption is needed or granted. Read
as "does a production caller exist", the #6004 test below is satisfied — it
reaches `sweep_once_with`, which is production code — while the judgment rejects
it. So what the reviewer owes is a specific judgment they RUN, and a verdict they
act on in the review rather than deferring to a follow-up issue.

**State the condition as a judgment you run, never as a shape you match.** A
static form — "a test that calls the helper directly and only asserts is in
violation" — misclassifies. Applied literally to the #6004 PostgreSQL test it
returned *no violation*, because that test does reach deep, through
`sweep_once_with`. The judgment below returned *violation* on the same code,
from the same reviewer, the same day.

> Delete the production call site the test claims to protect. Does THAT test —
> the one making the claim under review, not the module around it — go red? If
> it does not, the coverage is nominal.

Running it takes a build. A reviewer who cannot build returns NO VERDICT on this
gate and says so, rather than passing the claim by default. NO VERDICT is not a
pass: the claim stays open until someone who can build runs the judgment and
returns one. When running it:

- **Warning count is not a substitute signal.** W2 below is why.
- **Aim mutants at the wiring, not only at predicate bodies.** A mutation table
  that perturbs only predicates can pass in full while nothing pins the wiring.
- Declare the expected test count before the run and compare it against the
  `running N tests` line.
- Check that each mutant's binary hash differs, which catches a shared `target/`
  serving a stale binary. This toolchain's link step is not bit-reproducible
  (independently reproduced 2026-09-18), so rebuilding identical sources also
  yields distinct hashes. Distinctness is therefore a necessary condition, not
  evidence that the mutation took effect; do not read more into it than that.
  Equality is not its mirror: precisely because a relink cannot land on the
  previous hash by chance, equality means no relink happened, so the run never
  built the mutant — treat that run as INVALID and rerun it, rather than as a
  result to interpret. (An earlier draft closed this bullet by declaring
  equality uninformative, which contradicted its own opening clause and let two
  readers take opposite instructions from one bullet — the ambiguity this
  procedure is written to prevent, reproduced inside the procedure itself.)

**Evidence — PR #6004, 2026-09-18.** With all seven tests in the module running,
PostgreSQL included, three wiring mutants survived:

| Mutant | Manipulation | Result | Warnings |
|---|---|---|---|
| W1 | delete the single production call site in `framework_setup` | 7 passed | 189 → 195 (+6) |
| W2 | `return false` from the spawn function before it spawns, so the sweep never starts | 7 passed | 189, unchanged from baseline |
| W3 | remove both witnesses from the production sink | 7 passed | 190 (+1) |

W2 is why this gate is a human judgment and not a warning-count check: every
symbol stayed referenced, so the warning count did not move by one. No
warning-based gate can catch that **in principle**; a person has to run the
judgment.

Why all seven still passed: that test injects a `CapturingSink` in place of the
production sink and drives `sweep_once_with` directly, so the production sink's
decision logic never executes. **A test that injects a fake does not pin what
the fake replaced.**

Repair, in priority order:

1. **Make the production value consumed**, so the type checker enforces the
   wiring. This document's own anchors were repaired that way in #4268: a
   comment label could outlive the reference it named, so the anchor set is now
   parsed from compiler-checked code and no comment is trusted.
2. **Otherwise add a lexical wiring assertion, in a test whose NAME states what
   the assertion protects.** Put it on an existing test when that test's name
   already makes the claim; open a new id when it does not. The rule is the name,
   not the id count. "Never add a test id" would be a shape rule, and this
   section's own thesis forbids shape rules: a reviewer applying the count
   literally and one running the judgment diverge, exactly as they did on the
   static form above. `docs/pr-cap-check.md` sets the only size limit, net +5000
   code lines, and test and manifest paths follow its exclusion policy, so an id
   costs little. Spend one when the name buys a claim; do not spend it to restate
   one an existing test's name already makes. The assertion reads **the module
   that holds the production call site** through `include_str!` and asserts that
   the call site appears exactly once. Identify its source by content, not test
   relation. Use distinctive executable syntax—a qualified call with arguments or
   a predicate such as `&& !preserve_on_cancel`—never a bare identifier prose can
   repeat. Count after excluding comments and strings. A raw-source guard must
   find exactly one intended executable match; `find()` can accept earlier prose.

A lexical guard is the fallback, not the goal: it pins that the call site
*exists*, not that the call is *meaningfully wired*.

## Reference format

Code anchors below are **symbol-path references**, not `file:line` (which
decomposition silently breaks — #4268). Each machine-checkable anchor is an
inline `sym:` span, e.g. (this fenced example is illustrative and is NOT itself
checked, so it cannot pad the anchor set):

```
sym:<module>::<path>::<Symbol>
```

Paths are written from `src/services/discord/`; a path that starts with
`provider`, `turn_orchestrator` or `tui_o` is written from `src/services/`. The
gate is enforced in two halves, each by the tool that can actually prove its
half:

- **Existence is proven by the compiler.** Every `sym:` anchor here has a
  matching real reference in a `#[cfg(test)] mod relay_state_contract_refs`
  block. The blocks live in `turn_finalizer.rs`, `mailbox_finish.rs`,
  `recovery_known_ids.rs`, `receipt_settle.rs`, `health/relay_state/lease.rs` and
  `outbound/o_writer_io.rs` — split by module visibility. A reference is a
  `use <path> as _;` (functions/items), a `let _ = <Type>::<assoc_fn>;`
  (functions and associated functions), or a
  `let _ = |x: &<Type>| { let _ = &x.<field>; };` (fields — `use` cannot name a
  field). Each fails to **compile** if its symbol is renamed, moved, or removed,
  and `cargo check --workspace --all-targets` (a required CI gate) compiles those
  blocks. So a rename trips CI regardless of raw strings, macros, or cfg — the
  compiler is the source of truth for existence. The block's cfg gate and every
  attribute inside it are checked against byte-exact whitelists (no cfg parser):
  the gate must be `#[cfg(test)]` or `#[cfg(all(test, unix))]`, and the only
  attribute allowed inside the block is `#[test]`. `unix` is allowed because the
  only required PR Rust compile is the `lint` job's clippy (a Linux runner,
  where `cfg(unix)` is true), so that required job compiles the block; the
  windows lane is advisory/non-required and skipped for relay-only changes, so a
  windows/non-ubuntu gate would run in no required job. The native receipt is
  `#[cfg(unix)]`, so its anchor block is `#[cfg(all(test, unix))]`.
  Anything else fails loudly — a feature/non-test or non-ubuntu block gate, a
  malformed cfg, or an item-level `#[cfg(feature = "never")]` on a reference that
  would drop it from the compile while the block survives.
- **Doc↔code agreement is proven by `scripts/check_contract_symbol_refs.py`**,
  which does only a cheap exact set comparison: the distinct `sym:` anchors here
  must equal the distinct anchors the checker **parses out of the reference
  expressions themselves** (resolving `super::` / `crate::services::discord::` to
  the paths above). It parses no Rust definitions and reads no comments, so there
  is nothing for a text bypass to exploit. It runs in
  `scripts/ci-script-checks.sh` and as an unconditional `ci-pr.yml` step (a
  relax-safe branch must not skip a contract gate).

When you move contract code, update the `sym:` anchor here **and** its
compiler-checked reference together.

**How the two halves stay on together in CI.** The set-comparison half is an
explicit `ci-pr.yml` step. The compile-existence half is the required
`lint` job's clippy compile; a `relay_contract` path filter (the anchor files it lists, this
doc, and the gate script) force-runs it for doc-only binding changes as well as
Rust changes. No branch-name escape hatch may skip either half.

**There is no "mislabeled comment" gap.** The anchor name is derived from the
reference the compiler checks, so no comment is trusted and none exists: comment
out or `use super::*;`-replace a reference and its anchor disappears, tripping
the set comparison.

---

## I8. A mailbox turn is released only by its exact episode identity (#4595)

- Definition:
  - every `CancelToken` carries one immutable durable nonce
    (`sym:provider::CancelToken::turn_nonce`), and the mailbox actor copies it
    into `ChannelMailboxSnapshot::active_turn_nonce`
    (`sym:turn_orchestrator::ChannelMailboxSnapshot::active_turn_nonce`) in the
    same step that admits the turn;
  - the native input owner stores the same nonce with its episode, so a restart
    still knows which turn it was.
- Producers: Discord intake, headless intake and the native input owner bind the
  nonce when the mailbox admits the turn.
- Consumers: every release goes through one mailbox-actor step that compares
  `(user_msg_id, turn_nonce)` and the start cutoff before it takes the token.
  Its entry point is
  `sym:mailbox_finish::mailbox_finish_turn_if_matches_episode_started_before_with_actor_without_completion`,
  which also compares the captured `Arc<CancelToken>` itself when given one. A turn that never
  started is given back through
  `sym:mailbox_finish::unwind_unstarted_turn`, which names its own token the same
  way.
- Legacy policy: a missing nonce is an exact legacy identity, never a wildcard. A
  legacy claim is released only by a legacy release, and the other way round.
- Invariant: releasing episode A changes nothing when episode B holds the slot,
  also when B has the same message ID under a different nonce. B's token, owner,
  message ID, nonce, queue and `global_active` stay as they are.
- Violation surface: a late cleanup cancels the turn that followed it, drops
  queued work, or lets `global_active` fall below the real number of turns.
- Enforcement: the actor predicate itself, and the regression tests of
  `turn_finalizer` and `mailbox_finish`.

## I20. A live turn is proven by progress, not by the presence or age of its bookkeeping (#5996)

- Definition: a consumer deciding whether a turn is still working may not read it
  from the EXISTENCE of a bookkeeping record — the mailbox's active-turn slot, a
  queue entry, a dispatch reservation — nor from that record's AGE. Progress
  evidence is something a finished turn cannot produce and an unfinished one can,
  or the reverse: a durable completion, a stored receipt, or a measured end of
  the process that ran the turn. Existence and age are admissible only as a
  bounded fallback where the evidence cannot be read, never as the authority.
- Unmeasured is not "finished". A value that could not be read must keep the
  state it would have retired. A wrongly kept turn can still be stopped by hand;
  a wrongly retired one has lost its answer.
- Consumer — releasing a cancelled turn. `zombie_foreground_release` frees the
  slot only if the mailbox still holds the turn, the turn was cancelled, and the
  provider process is measured as gone (`Some(true)`). `None`, a process that
  could not be probed, keeps the slot. For a Herdr turn the host must confirm the
  end of exactly that turn first (`host_liveness::herdr_turn_end`).
- Consumer — catch-up. The scan skips a message whose ID it already knows, and
  the arm that knew it decides whether the stored read position may pass that
  message (`catch_up::frontier_evidence`): a turn that took exactly this ID, a
  confirmed delivery or an earlier paste is evidence; a place in the queue, a
  dispatch reservation or having been merged into another turn is not. A skip is
  retried by the next scan, an advanced position is not.
- Consumer — the dispatch reservation.
  `sym:recovery_known_ids::live_pending_dispatch_message_ids` reads a reservation
  as live while its caller still holds the lease, or for 10 seconds
  (`PENDING_USER_DISPATCH_LEASE_ORPHAN_AFTER`). An abandoned one reads as not
  live, so a leaked marker can never hide an unanswered message. The cost
  decides the direction: a false "recover" costs a duplicate, a false
  "suppress" costs a message.
- Consumer — `POST /api/doctor/stale-mailbox/repair`. It refuses with
  `queue_not_empty` while the mailbox holds input, and refuses when the channel
  still shows an execution it cannot verify. Held input is also what a stuck
  queue looks like, so the refusal says "not proven idle", not "alive".
- What this rule does not give you: permission to retire state because no
  progress evidence was found. That is the unmeasured case, and it keeps the
  state.
- Violation surface: retire on presence or age and a live turn loses its answer (the
  #5951 (b) shape); trust presence or age as liveness and the queue wedges behind a
  turn that finished — 12 minutes on channel EXAMPLE_CHANNEL_ID on 2026-09-18, with
  `effective_state` already reading `idle`.
- Enforcement: the tests of the consumers above. The list is an enumeration, not
  a survey: look for the shape — a decision made on existence or age — in new
  code too.

## I21. A turn-lifetime writer names the episode it observed (#5951)

I21 extends I8 from the mailbox slot to every writer that ends turn-lifetime
state.

- Authority. The mailbox slot is the authority for "a turn is running on this
  channel". The native owner's queue file is the durable record of the input
  behind it.
- Episode identity: `(user_msg_id ≠ 0, turn_nonce, start cutoff)`. The nonce
  compares exactly (I8). The cutoff is an `Instant` captured BEFORE the
  observation the writer decided on, so an episode admitted after that
  observation cannot match. A writer that holds the episode's own
  `Arc<CancelToken>` also compares the pointer.
- Writer grades. Everything that releases a turn, and every channel-wide purge of
  queued work, is exactly one of these. Cancelling one exact queued message
  (`mailbox_cancel_queued_primary_message`) ends no episode and is outside them:
  1. OWNER — the episode's driver ends its own episode with the identity it
     captured. It needs no progress evidence.
  2. OBSERVER — a repair or recovery path ends an episode it observed, by the
     observed identity and cutoff. The decision also needs I20's evidence. Every
     later side effect names the same episode, because a successor may claim the
     slot the moment the release commits.
  3. TEARDOWN — an explicit user or operator command (`/clear`, a forced stop, a
     routine reset) that ends whatever is there. The command is the authority. An
     automatic sweep has no such authority and needs I20's evidence for what it
     destroys.
  Forbidden as authority: channel scope alone, a message ID alone,
  `user_msg_id == 0` alone, the `cancelled` flag alone, age, or a session name.
- Actor incarnation. A mailbox actor closed by a registry purge refuses every
  mutation, not only starts: the channel's queue file and completion signals
  belong to its registered successor. A caller must be able to tell that refusal
  from an accepted mutation before it publishes anything about the channel. What
  must outlive one episode (the re-mint fence) is shared with the successor actor.
- A refusal is fail-closed and visible. A mismatch or a closed actor leaves the
  successor's token, owner, message ID, nonce, queue, reservation and
  `global_active` unchanged and is reported in the result or the log.
- Violation surface: the successor of a finished turn is cancelled, or a queued
  message disappears although nobody asked for it.
- Enforcement: the mailbox actor's identity checks and their tests.

## I22. A turn is settled once, and settling admits the queue once

- Definition: `sym:herdr_terminate::settle_captured` releases the captured
  mailbox episode through `turn_finalizer::settle_rowless`, a direct release
  and bookkeeping call, not an additional actor or queue. The mailbox checks
  message, nonce, start bound and token identity together (I8). The direct
  claim also requires a nonzero message, the current generation and a nonempty
  nonce matching the captured episode digest. A channel whose settlement waits
  holds no other channel's settlement lane.
- Producers: retiring a hosted session settles the captured turn. An agy
  recorded relay normally releases its own slot; a captured agy turn at hosted
  termination obeys the same exact-token release contract.
- Invariant:
  - a turn that a native input owner holds stays with native settlement (I26),
    including ownership acquired between capture and release;
  - only the invocation that removes the captured token clears reactions,
    lowers `global_active` by exactly one and publishes queue admission once;
  - a duplicate or a different active token is not released. The caller checks
    `sym:herdr_terminate::confirm_captured_released` against the captured mailbox
    before reporting retirement without winning a release;
  - an unreadable or replaced mailbox cannot prove retirement, and cancellation
    of the waiting HTTP caller does not cancel release bookkeeping already in
    the spawned settlement task.
- Violation surface: two "queue eligible" events start two turns at once, or
  `global_active` drifts and the restart drain waits for a turn that is gone.
- Enforcement: the tests in `herdr_terminate::tests` and the mailbox identity
  contract. The relay-authority mutation gate removes the exact token argument
  in `turn_finalizer::episode::claim` and must see
  `idle_cleanup_requires_the_same_expired_rowless_turn` fail.

## I23. One delivery lease per channel, and a late release keeps the successor

- Definition: `sym:health::relay_state::lease::DeliveryLeaseCell::acquire` and
  `sym:health::relay_state::lease::DeliveryLeaseCell::release`. A lease is a token
  with a deadline.
- Producers: the writer's port
  (`sym:outbound::o_writer_io::ChannelLeases::from_shared`) takes the lease of the
  channel before a request leaves, and gives it back when the result is recorded
  or the writer drops the work.
- Consumers: the idle session cleanup and health read it. A channel with a held
  lease is not idle.
- Invariant: a held lease admits nobody else until its holder releases it or its
  deadline passes. A holder that comes back after its deadline releases nothing:
  the token no longer matches the successor's.
- Violation surface: two requests for one channel overlap, so pieces arrive out
  of order or twice; or a cleanup removes a session while its answer is still
  being sent.
- Enforcement: the two tests in `lease.rs`; the relay-authority mutation gate
  reverses each comparison and must see them fail.

## I24. The writer records a post before it sends it, and settles an unknown result from the channel's history

- Definition: the ledger of a channel holds one `Prepared` entry before each
  request and one outcome entry after it.
- Producers: `sym:tui_o::writer::PostOutcome::Created` by this bot is recorded as
  posted. `sym:tui_o::writer::PostOutcome::Refused` and
  `sym:tui_o::writer::PostOutcome::Withheld` are recorded and stop the writer.
  `sym:tui_o::writer::PostOutcome::NotSent` — PostgreSQL did not answer before the
  request, or Discord answered only 429 — means that no message exists, so the
  piece stays owed and is sent again after 30 seconds, or after the later time
  Discord named in `Retry-After`. A piece an operator approved stays owed under
  that approval, across restarts.
  `sym:tui_o::writer::PostOutcome::Uncertain` — a server error, a timeout or a
  broken connection — means the message may exist, so the writer reads the
  channel's history and records what it found: posted, not found, ambiguous or
  unresolved.
- Invariant: a post whose result is unknown is never sent again before the
  history was read, and a restart finds the open entry and settles it the same
  way before any later piece leaves.
- Violation surface: a doubled answer after a Discord outage, or an answer that
  stops in the middle without an alarm.
- Enforcement: the writer's actor tests; the relay-authority mutation gate skips
  the history read and must see
  `local_retry_survives_actor_restart_and_keeps_following_work_behind_it` fail.

## I25. A channel's answers have one publisher

- Definition: `sym:tui_o::cutover::owns_output` answers whether the writer owns
  the output of a channel.
- Consumers: a Claude or Codex turn leaves its answer to the writer; agy's answers
  go through its recorded relay.
- `sym:tui_o::cutover::cleanup_reach` has a third answer, `Unknown`, for a
  channel whose owner is not decided. No relay path deletes a message on it.
- Violation surface: the same answer appears twice, from two publishers.
- Enforcement: the cutover tests and the settlement tests of the writer.

## I26. The receipt of a turn is stored before its slot is released

- Definition: `sym:receipt_settle::commit_native_receipt` stores the terminal
  receipt of a turn in PostgreSQL. It refuses a turn without a message ID, a
  channel or a nonce.
- Producers: the native settlement runs its steps in a fixed order: terminal
  receipt, release of the mailbox slot, queue eligible. Each step is claimed and
  acknowledged in the owner's file, so a restart continues at the step that was
  not acknowledged. The turn is rebuilt from the context that was stored when it
  started; a turn without that context is refused, not guessed.
- Consumers: the receipt names every input the turn consumed, including one
  delivery origin per Discord message
  (`sym:receipt_settle::delivery_origins`), so catch-up on any node can tell that
  a message was answered (I27).
- Invariant: when such a turn has given its slot back, its receipt exists. If the
  receipt cannot be stored, the slot stays held and the settlement is tried again.
- Violation surface: after a crash the next start answers the same message again,
  or an answered input is reported as lost.
- Enforcement: the native receipt and completion tests of `turn_finalizer`.

## I27. Recovery starts nothing that a receipt, a ledger or a queue already covers

- Definition: `sym:recovery_known_ids::recovery_known_arms_and_ids` collects the
  message IDs a channel already knows, each with the source that answered for it.
- Producers: the mailbox and its queue, the dispatch reservation, the native
  owner's queue file, the completed-turn ledger, the PostgreSQL receipts and the
  records of pasted inputs.
- Consumers: both catch-up phases. If the shared receipts cannot be read, the
  scan stops for that channel and is tried again later.
- Violation surface: a restart answers a message twice, or skips one that nobody
  answered.
- Enforcement: the catch-up tests.

## Appendix: TUI O unseen resume boundary

The unseen-resume baseline was checked against main `538af4dbd`. R5-2 (`47901f438`)
allows an in-session resume into a first-seen session to be adopted at its SessionStart; it
does not establish a resume byte boundary (`src/services/claude_tui/source_verify.rs:361–390`).
The boundary-resolution CLI was retired (#7266). Existing durable boundary records remain
readable; unresolved sources stay Pending. Use ordinary `/clear` to start a fresh session,
following the [current recovery notes](tui-o-writer-canary-runbook.md#9-resolve-an-unseen-resume-boundary).

| Contract | Current code evidence |
|---|---|
| First-seen source: no stored cursor or rotation link; a Resume without a verified parent starts Pending and raises `BoundaryPending`. An earlier unread binding also forces Pending. | `src/services/tui_o/writer/rotation.rs:592–604`; `src/services/tui_o/writer/past_bind.rs:29–39` |
| Pending spools history and new rows but derives no delivery work. It is not a completed delivery or a discarded source. | `src/services/tui_o/store/rotation.rs:23–29`; `src/services/tui_o/writer/rotation/owe.rs:37–42` |
| This build has no operator boundary-resolution command. Pending history stays retained; ordinary `/clear` starts a fresh session. | `docs/tui-o-writer-canary-runbook.md` §9; `src/services/discord/commands/control/clear_teardown.rs` |
| Existing `BoundaryResolved` records retain `from` and `excluded_range: 0..from`; writer startup applies Pending → `Owed { from }` and replays retained records. | `ChannelStore::apply_resolved_boundaries`; `Sources::resume_selected` |
| The historical prefix `[0, from)` is excluded; records starting at or after `from` remain owed, subject to the existing parent mask. | `src/services/tui_o/store/ledger.rs:75–82`; `src/services/tui_o/writer/rotation/owe.rs:37–42` |
| Pending is not collectible; both the writer collector and the direct store GC path refuse it. | `src/services/tui_o/writer/rotation.rs:880–889`; `src/services/tui_o/store/rotation.rs:135–140`; `src/services/tui_o/store/spool.rs:588–596` |
| `tui_o:boundary_pending:<channel>` makes health at least degraded: the boundary is unresolved and output withheld, without proving loss or duplication. After successful resume or capture, health is reconciled from all selected Pending links: suspended sources are excluded, but retired selected sources still count. The reason clears only when that count is zero. | `Sources::{resume,capture,reconcile_boundary_pending}`; `Sources::resume_selected`; `AlarmRouter::reconcile_boundary_pending` |

New Codex rehydration can record `CauseSource::Launch` only when (1) the current spawn nonce
matches a schema-1 Codex context, tmux session, channel and runtime owner; (2) that context is
`fresh`, uses `shadow` policy and names no expected native session; (3) the native verifier
confirms a regular rollout under the provider root, matching UUID/path, CLI non-child metadata
and stable file identity; and (4) its native creation timestamp is present and no earlier than
the context. This uses `pane_registration::codex_launch_cause::cause` and
`verify_codex_hook_source`; the existing earlier-unread-binding guard still overrides Startup.

Condition (5), when `first_prompt_digest` is present, requires its SHA-256 to match the first
real user input's original UTF-8 text. The shared extractor selects that input, excluding
synthetic records; its trimmed return value is not hashed. Raw text parts are joined with
newlines without trimming. An incomplete header or prompt, or an unavailable/replaced file,
defers registration until a later tick; definitive mismatches remain observed. This first-bind
classification does not reclassify old Pending links, including the investigated sequence 122.

Unseen-resume byte boundaries and existing resume Pending states have no automatic resolution
policy. Hook publication time, elapsed time and EOF are not exact resume-position evidence.
Automatic boundary work may resume only with a provider signal proving the exact resume byte
position or a separately verified boundary contract. This does not remove the existing verified
parent-lineage classification (`src/services/tui_o/writer/rotation/owe.rs:44–60`).

Acceptance evidence below is the existing test source, not a new test execution:

- `an_adopted_resume_holds_its_rows_until_an_operator_resolves`
  (`src/services/tui_o/writer/reclaim_tests.rs`) drives the adopted
  resume into Pending, checks one alarm, no posts and a retained spool, then selects the end of
  history and starts another writer; only the new `b out` is posted.


An operator resolution only appends `BoundaryResolved`. Verify the actual managed writer reopen,
retained-output delivery and reconciled health; a successful CLI command alone does not apply
the boundary or establish recovery.

## How to add a new invariant

1. Document it here with the same structure (definition, producer,
   consumer, surface, key).
2. Wire `record_invariant_check(condition, InvariantViolation { ... })`
   at every producer site so violations are observable in
   `observability_event` rows (counters + recent records).
3. Add a regression test that intentionally violates the invariant to
   prove the check fires, and run the production-entrypoint judgment on it
   (see "Coverage claims are gated on the production entrypoint").
4. Reference this document from the relevant sub-issue under #1222.

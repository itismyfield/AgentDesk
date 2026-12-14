# Held answer pin and native custody row identity (#8081, #8118)

Baseline code SHA `d94e44667ebce8306f8f7781b1dbb2a34009bb36`.

The candidate thread's second turn held its answer while the native receipt waited on a busy registry (`native control cache busy`). The session relay sink then pinned the held answer into the inflight row. The pin rewrote `output_path` to the canonical transcript path. Every native close compares that string with the ticket's bound source, so the episode's own row read as another execution and the lease stayed held.

| Configuration | Result | Counterexample or checked property |
|---|---|---|
| `HeldAnswerRowIdentityBefore.cfg` | Expected RED | `RowNamesTicketSource`: after `Pin` the row names the canonical path. `OwnLeaseReleased`: `Release` is never admitted and the lease stays held. |
| `HeldAnswerRowIdentityAfter.cfg` | GREEN | The pin keeps the bound path, the own row is admitted and the lease is released. |
| `HeldAnswerRowIdentityAfterForeign.cfg` | GREEN | `ForeignNeverReleased`: a row of another execution is never admitted. |

`python3 scripts/ci/statecharts_tlc.py --base origin/main` with tla2tools 1.7.4: PASS 3/3, 12.5 s.

## Code coordinates

| Step | Code |
|---|---|
| Bound source of the turn | `src/services/discord/turn_finalizer/native_prepare.rs:120` writes the attempt's transcript string into the row, and the ticket's source carries the same string. |
| Pin of the held answer | `src/services/discord/session_relay_sink.rs:135` (`pin_answer`) compares canonical paths at line 183, then wrote the canonical path at line 205. It now keeps the row's own path and fills it only when absent. |
| Raw comparisons | `Intent::owns_row` in `src/services/tui_input/human_frame/history/v2/native_control.rs:26`, refusing at line 354. Terminal `matches_row` in `src/services/discord/turn_finalizer/terminal_handler.rs:637`. Boot `owns_row` in `src/services/discord/turn_finalizer/native_restore.rs:254`. |
| Custody admission | `Custody::admit_release` in `src/services/discord/turn_finalizer/native_policy.rs:51` loads the row and calls `try_native_control_with_notice`. `admit_control_with_notice` in `src/services/turn_orchestrator/policy_close.rs:84` runs it for every exact-actor release. |
| Refused closes | Reaper and `!stop`: `persistence_error` becomes `NativeControlCustodyDenied` at `src/services/discord/turn_finalizer/episode.rs:124`. Operator release: `src/services/discord/turn_finalizer/operator_release.rs:594`. |

The `cache busy` refusal itself is retried on the next writer poll (`src/services/tui_o/writer/rotation/owe.rs:842`). It only explains why the answer was held and pinned on that turn.

## Execution evidence

The regression `a_held_answer_keeps_the_row_its_native_custody_can_release` in `src/services/discord/session_relay_sink/o_adoption_e2e_tests.rs` holds a candidate answer whose transcript is reached through a symlinked directory. It then asks native custody to admit an operator release with the pinned row. A row with another execution nonce is refused, and the episode's own row is admitted.

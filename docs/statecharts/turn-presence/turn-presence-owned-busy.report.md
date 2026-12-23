# Owned front against consecutive self-started turns

A turn the pane starts itself, such as a background task notification, holds no mailbox token. When the owner drive hands an owned front to an idle pane, the readiness wait can be interrupted by the next self-started turn. The front is then held. A front can also be held at turn completion while an older turn still holds the token. A later self-started turn then leaves the witness reading `not_idle`. Before the fix, the supervisor woke the owner only at an observed Idle transition without a token, so the front could stay held for every idle gap.

## TLC 1.7.4 results

| Configuration | Result | Observation |
|---|---|---|
| [Before](TurnPresenceOwnedBusyBefore.cfg) | FrontJoins FAIL as expected | Idle wake, readiness wait, self-started turn, held. The busy observation wakes nobody, so the cycle repeats forever. |
| [Fixed](TurnPresenceOwnedBusyFixed.cfg) | PASS | Each observed busy spell wakes the owner once, with or without a token. Its pass reads Busy and pastes the front into the running turn. |

The model assumes that a turn lasts at least one presence tick, while an idle gap may be shorter. It also assumes that a busy-spell wake reaches the pane before that spell ends.

## Model transitions and code

| Transition | Code location |
|---|---|
| `Observe` | `discord/turn_presence/supervisor.rs` `apply`: the Idle `wake` call and the Busy `busy_woken` wake |
| `Pass` | `discord/router/message_handler/intake_turn/owned_busy.rs` `OwnerTurn::early`: Busy runs `prepare` and `paste_busy`; Herdr Idle waits for readiness |
| `StartTurn` | [T3 이전 claim](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tui_prompt_relay/synthetic_start/claim.rs): a self-started turn claims no mailbox lease |

Regression tests: `turn_presence::supervisor_tests::an_owned_front_joins_consecutive_self_started_turns_at_each_busy_spell` and `late_tests::a_front_held_behind_a_background_turn_joins_the_next_self_started_turn_pg`. The second test follows the actual path: `turn_completion_pending`, a background turn, then a busy-spell wake and paste.

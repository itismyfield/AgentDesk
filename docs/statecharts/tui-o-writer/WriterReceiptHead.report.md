# Writer receipt head of line

Refs #9054 P4a (R-d), #8510. Baseline `add4df88cb`.

The writer offer loop in `src/services/tui_o/writer/rotation/owe.rs` submits only the first pending membership receipt of a source per poll (`:838`) and skips that source's evidence offers while any receipt is pending (`:870-873`, `:888-893`). Candidates are in transcript order (`src/services/tui_o/writer/input_facts/native/receipt.rs:125-231`), so an old ticket comes first.

The model has two tickets of one source: `old`, a delivered attempt whose original also has a NotSent sibling attempt, and `new`, the next Primary turn. `Mode` selects how the old receipt is judged:

| Config | Mode | Result |
| --- | --- | --- |
| [WriterReceiptHeadBefore.cfg](WriterReceiptHeadBefore.cfg) | `collision::rival` counts the NotSent sibling, so the old receipt is refused on every poll | `NewEventuallyComplete` and `NextInputInjected` break: the new turn stays open until the next input cancels it, and that input is queued |
| [WriterReceiptHeadAfter.cfg](WriterReceiptHeadAfter.cfg) | the NotSent sibling owns no native row, so the old receipt is accepted | all rules hold |
| [WriterReceiptHeadSkip.cfg](WriterReceiptHeadSkip.cfg) | rejected alternative: on refusal, move on to the next receipt | `NoOvertakeUncommitted` breaks: the new receipt is recorded while the old one is uncommitted |

`CancelHasNoCheck` holds in every mode: a foreign Cancel settles the turn without the done reaction.

| Model transition | Code |
| --- | --- |
| `Receipt` | `owe.rs:838-893` → `Port::receipt` → `try_scoped_native_receipt` (`src/services/tui_input/human_frame/history/v2/native_receipt.rs:84-90`) → `collision::contested`/`rival` (`v2/collision.rs`) |
| `Evidence` | `owe.rs:935-970` → `Port::offer` → `submit_native` → `native_completion::record` → `native_input_turn_done` (`src/services/discord/turn_finalizer/native_completion.rs:83`) |
| `NextInput` | the next Discord input: a foreign Cancel of the open turn and a queued input, or direct injection when idle |

Code regression: `an_old_receipt_beside_a_not_sent_sibling_does_not_hold_the_next_turn_open_pg` in `src/services/discord/turn_finalizer/native_receipt_tests.rs`.

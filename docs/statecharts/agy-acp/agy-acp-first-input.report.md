# First input after ACP completion (#8339)

Base: `8f5e7f40b8`. The witness trace below models the next queued input, not the two earlier direct start attempts. The next head may be queued before the previous turn ends. `Complete` and `Failed` are terminal dispositions; outstanding prior-owner custody is tracked separately from the terminal disposition.

The split follows the reattach actions in [HerdrMissingBound](../session-lifecycle/HerdrMissingBound.tla), the readiness re-drive in [HerdrBusyHandoff](../session-lifecycle/HerdrBusyHandoff.tla), and the completion-versus-wake boundary in [AgyAcpQueueCompletion](AgyAcpQueueCompletion.tla).

## Code boundaries

| Step | Boundary |
|---|---|
| Previous terminal and prior custody | `store/agy_delivery.rs` distinguishes the recorded terminal from the release, queue and complete stages. `herdr_row_end/owner.rs` separately owns genuine prior-process inflight recovery. |
| Gate queued input | `queue_dispatch.rs` checks the prior-row hold, then calls `herdr_reader.rs` first-input admission before taking the legacy queue head. The owned counterpart is `provider_dispatch/owner_input.rs`. |
| Transcript attach | `herdr_reader.rs` classifies refusal and `tui_prompt_relay/herdr_source.rs` requires a TUI pane transcript baseline and registers its source. The recorded output route does not depend on that publication. |
| Probe unavailable | The test transport intentionally denies `SessionSnapshot` in `session_host/herdr/transport.rs`. Repeating the same probe does not grant authority. Exact owned-pane process and peer evidence is a separate witness. |
| Queue pickup and actual start | The idle backstop in `queue_io/backstop.rs` retries queue admission. The `queue_dispatch/kickoff.rs` KICKOFF log records dequeue before provider start. The recorded writer in `writer/agy_delivery/producer.rs` independently checks prior delivery completion, the exact execution and its resume evidence before starting. |

## Targeted TLC results

| Case | Invariant | Liveness |
|---|---|---|
| Before: generic transcript gate also applies to recorded output | RED: `NoRestartHoldForSettledRecorded` | RED: `QueueEventuallyKicksOff`. A settled recorded turn reaches `FirstInputHold`, receives `ProbeFailed`, then the backstop repeats the same path without KICKOFF. |
| After: apply the transcript gate only to its source contract | GREEN: all invariants | GREEN: both properties. The recorded head reaches KICKOFF after prior custody settles; a transcript head can attach and start when its witness is exact. |
| After: exact resident proof stays unavailable | GREEN: prior custody is retained and `NoStartWithoutExactWitness` holds | GREEN: recorded queue pickup is not contingent on the unrelated transcript attach. Actual start is required only once exact evidence exists; an unverified transcript head is not assumed attachable. |

Checked these three configs only with `scripts/ci/statecharts_tlc.py` in an isolated model root: 3/3, zero incomplete. Expected RED violations are recorded in the per-model expectations. This is a model check, not Rust RED→GREEN or DEV_VERIFY. Fairness covers internal retry and ready-start actions. The normal config also assumes eventual evidence; neither a failed probe nor a backstop tick manufactures proof.

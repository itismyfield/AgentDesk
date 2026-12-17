# ACP saved-selector recovery

[State chart](agy-acp-selector-recovery.chart.mmd) · [Model](AgyAcpSelectorRecovery.tla) · Code baseline `1ea2add3eaf70cef7f2cf5b9487fa5daf9c1426a` (#9583).
Model SHA256 `e89670f19fec1339893c494bdeac409b4653a6cd128912e48a563e9a5ee6082e`.

| Transition | Boundary |
|---|---|
| Saved selector → setup | Read the exact persisted selector of the bound agy execution. A confirmed resident session avoids attaching again; a restart requires setup on the new child. |
| Setup → attach → bind | Use `session/load` when advertised and otherwise use advertised `session/resume`; an exactly unsupported load may try the latter once. History updates during load do not become current input output. |
| Exact refusal → fencing | Compare-and-clear only the rejected selector belonging to the current owner. Other attach errors are not evidence that a selector is gone. |
| Fence → fresh creation | After an exact refusal, only successful fencing permits the same accepted input to reach `session/new`. If the database fails or ownership changes, the stale caller cannot clear the newer value or send. |
| No supported attach or internal retry exhausted → fresh creation | An unrelated exact internal error gets one retry. These paths do not preemptively clear the previous selector; successful fresh binding replaces it under the previous-value check. Other errors can stop before dispatch. |
| Fresh creation → bind → prompt | Save the new selector for that owner before admitting the same input, with the existing context-loss indication. There is no old data migration and the pre-send fallback cannot retry a sent input. |
| Completion → next input | Reuse the resident session or the newly saved selector after restart. A restart after durable fencing but before fresh creation does not make the old selector eligible. |

The code boundaries are `recorded_restore::open` and `recorded_turn::drive`
under `src/services/agy_acp/relay/`, the relay idle tracker, and `Writer::replace_selector` in
`src/services/tui_o/writer/agy_delivery/producer.rs`.

The three-input healthy model assumes a working repository database, eventual
provider setup and response, retained input custody when retrying a pre-send
crash, and one such crash at most. These are conditions for the liveness
check, not a guarantee of replaying a request after an arbitrary crash.
The failure configuration checks safety only. It models unrelated attach
errors, a failed lookup or database fence, and a concurrent owner replacing
the selector. It does not model prompt delivery failures or authorize retries
after dispatch.

| Configuration | Expected and observed | Time |
|---|---|---:|
| AgyAcpSelectorRecovery | GREEN, no violations | 2.1 s |
| AgyAcpSelectorRecoveryFenceConflict | GREEN, no safety violations | 0.7 s |
| AgyAcpSelectorRecoveryDropInput | RED, `InputsEventuallyComplete` | 1.7 s |
| AgyAcpSelectorRecoveryNoFence | RED, `FenceBeforeFresh` and `NoRejectedSelectorReuse` | 3.1 s |
| AgyAcpSelectorRecoveryReplayLeak | RED, `NoReplayLeak` | 3.5 s |

Targeted TLC 1.7.4: 5/5 configs matched, 0 incomplete, 11.1 s total,
`STEP_RC=0`. The repository runner was pointed at a temporary model root
containing only these five configurations. This verifies the model and its
counterexamples, not on-device provider restore.

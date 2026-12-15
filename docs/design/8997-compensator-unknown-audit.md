# #8997: formerly unclassified compensators

The [audit table](8997-compensator-unknown-audit.tsv) covers all 187 `UNKNOWN` entries (5,377 source lines) from the [#8997 seed inventory](https://github.com/itismyfield/AgentDesk/issues/8997). The seed paths and line numbers are at [`b133358909`](https://github.com/itismyfield/AgentDesk/tree/b133358909272d093dc42d8ed163350b63423bea). The current source coordinates are pinned to [`5a6885e2a7`](https://github.com/itismyfield/AgentDesk/tree/5a6885e2a721a688b799a6b7260f6870571f4aaa), immediately before these deletions. Identify an entry by its baseline file, line and symbol; a same-name function in another module is not evidence of a move.

Each row records the behavior read in the current body or, for a removed function, the baseline body and the commit that removed it. A K-group names the behavior the function serves, not permission to remove it. In particular, an authoritative guard, an externally retried I/O call or a PostgreSQL regression can be essential even if a keyword or an old call count suggested compensation.

| Cause | Entries | Scope |
|---|---:|---|
| K01 | 4 | Health watchdog repairs for missing turn settlement |
| K02 | 13 | Residual terminal reconciliation, receipts and views |
| K03 | 25 | Restart recovery and replay custody |
| K04 | 0 | Duplicate response-body production |
| K05 | 10 | Queue progress and retry wake repairs |
| K06 | 11 | Session and host lifecycle cleanup |
| K07 | 0 | Legacy config and runtime-layout reads |
| K08 | 2 | Gateway lease and owner recovery |
| K09 | 8 | Stale turn and intake guards |
| K10 | 0 | Legacy database column backfill |
| K11 | 1 | Stranded provider draft recovery |
| K12 | 0 | Writer rotation and reader recovery |
| K13 | 0 | Foreign TUI start recovery |
| K14 | 0 | Duplicate Discord catch-up scanners |
| K15 | 2 | Proven unused seams and wrappers |
| Non-compensator | 111 | Required policy, contracts, evidence, observability, maintenance or tests |
| Unknown | 0 | |

Status is independent of cause: 152 live at the same source path and owner, 2 moved, 4 test/test-support only, 28 removed before this audit and 1 removed in this audit. The earlier removals and moves have exact commits in the table. The audit adds the original row-by-row classification, not a new repository-wide scan or an updated count for the entire seed inventory.

## Zero-caller removals

| Definition | Evidence and behavior retained |
|---|---|
| `InteractiveSessionHost::sweep_idle_workspaces` | No trait call or override remained after [`bcb22f6113`](https://github.com/itismyfield/AgentDesk/commit/bcb22f61133227d78e663b849c0871f0138f6072). The registry's concrete `HerdrHost::sweep_idle_workspaces` and its tests remain. This is audit row 161, not row 160. |
| `FollowupHost::herdr`, `FollowupHost::herdr_for_test`, `FollowupHost::legacy_tmux_for_test`, `FollowupHost::retire_for_test` | No call sites used these constructors or retire wrappers. The alternate Herdr constructor provided no Herdr fallback: the live warm-follow-up boundary accepts only a proved tmux session; the Herdr Bound path remains in the provider-specific owner. The live `FollowupHost::legacy_tmux`, `FollowupHost::retire`, and separately tested `InputTarget::legacy_tmux_for_test` remain. |
| `runtime_kind_mismatch_requires_recreate` | No caller, including tests. The production config mismatch gate still checks runtime evidence and defers to its host guard before cleanup. |

No test function or selector was removed. The two deleted dead-code suppressions were removed from their ratchet allocation; no budget increased.

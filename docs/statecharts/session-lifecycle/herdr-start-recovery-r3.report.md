# Herdr startup and Held recovery, r3

S0 models the proposed recovery behavior against AgentDesk `e592ab6f03a120b8e915eb557092b68f096d7f17`. The [expected-rule manifest](../expected.tsv) lists 47 `HerdrSessionR3*` cases, 22 `HerdrBusyReobserveR3*` cases, and the existing `HerdrMissingBoundFixedInput` and `HerdrMissingBoundFixedLaunchFailure` regressions.

SANY accepted all three modules. TLC 1.7.4 matched the manifest for all 71 cases, with 33 GREEN and 38 expected RED. The checker isolated each temporal property and reran safety after each counterexample so both seal violations were verified independently.

| RowEnd case | TLC | Result after the placed provider exits without launch evidence |
| --- | --- | --- |
| [Old](HerdrSessionR3RowOld.cfg) | GREEN | The former guard retires the row while its shell remains. |
| [Current](HerdrSessionR3RowCurrent.cfg) | RED `R3RecPendingExits` | The current guard leaves the unverified, placed shell pending. |
| [Design](HerdrSessionR3RowDesign.cfg) | GREEN | The quiet residue check confirms closure before RowEnd retires the row. |

The three runs share `StartLaunch`, `CreateOk`, `RecordPane` and `ProviderExits` through the existing SessionNext actions. The current-code guard takes its evidence requirement from `src/services/session_host/herdr_gate.rs:973` and `src/services/herdr_launch/retire.rs:98`. The design fixture abstracts the legacy-shell check and its exact close confirmation at `src/services/herdr_launch/unplaced.rs:173` and `src/services/session_host/herdr_gate.rs:1226`.

The lifecycle fixture models the late helper as an independent action. [Ignoring the seal](HerdrSessionR3MutIgnoreSeal.cfg) breaks both `R3NoExecAfterSeal` and `R3TerminalFencesExec`. [Closing with termination disabled](HerdrSessionR3MutDisabledClose.cfg) breaks `R3DisabledNeverClosesExecuted`. [Repeating a notice](HerdrSessionR3MutRepeatNotice.cfg) breaks `R3NoticeOnce`. The [controls fixture](HerdrSessionR3Controls.cfg) includes a command restart with its own disposition and retirement properties. The [restart-budget mutant](HerdrSessionR3MutRestartBudget.cfg) exercises daemon reboot separately.

The orphan fixture's first model run exposed a stale environment observation reaching a successor after the old orphan was closed and retired. `R3Environment` checks that the original orphan is still present before applying that observation. This follows the scope of the original pane, nonce and row in `src/services/herdr_launch/unplaced.rs:403`. The expected rules remain those of r3.

The [Held model](../input-single-path/HerdrBusyReobserve.tla) extends the existing `r` record and shares RH's owner and leaf deadlines. The `CurrentStart` cases reach the synthetic or Decision watch with no armed due and break `RHEndExactlyOnce`. The delivery and deadline witness cases use expected RED to show that a path exists. The repaired case may deliver before the due or settle the original with one notice, depending on the order of events. The historical `HerdrBusyReobserveTmux*` cases exercise the tmux path separately.

Internal steps use weak fairness. The conditional lifecycle cases assume the stated endpoint, identity, or own-source recovery. The responsive-host resume and Codex bind cases use an untimed submodel with separate timed fixtures for expiry. The bounded age and spacing values stand for deadline observations. Exact physical close and first-key races, real file durability, and incident replay require implementation tests.

# Campaign ledger deployment checks (#9061 s3)

Reference snapshot: `ae92c6caa051bb67579855b720d413d04ead38d7`, which combines public main `d94e44667ebce8306f8f7781b1dbb2a34009bb36` with s1 `f7a58c626f90f98b72c8991d3381348be6e4693f`. This is a contract model for the existing campaign DAG. [CampaignDeployment](https://github.com/itismyfield/AgentDesk/blob/7e624e755b5598d0bd655e7cf900d57435e2d70a/docs/statecharts/campaign-execution/CampaignDeployment.tla) models a different worker and is unchanged. Priority ordering is a read-only projection and is not a state transition here.

## Model and runtime boundary

| Action | Runtime boundary | Rule |
|---|---|---|
| `Arm` | Campaign node plan validation and save in `deploy_checks::plan` | Only an explicit managed plan arms a check. A different approved attempt does not inherit the former attempt's receipts. |
| `Observe` | Authenticated rollout receipt and fixed-target witness read; locked `deploy_checks::observe` | Partial target coverage, unauthorized or unverifiable inputs, a different target or rollout, old boot, wrong release/merge relationship, or wrong digest cannot advance the node. Identical and conflicting notifications don't rewrite it. |
| `Claim`, `Restart` | `deploy_checks::due_campaigns` and `claim` | Only one unexpired claim is current. After a worker disappears, an expired claim can be fenced and reclaimed without changing the verification deadline or losing committed checks. |
| `Revalidate`, `Settle` | Authenticated live witness recheck after claim; locked `deploy_checks::settle` / `settle_human` and `apply_verdict` | Only current boot, SHA and digest evidence admits settlement. The ledger rechecks the authorized observation, attempt, claim where applicable, and deadline. All required passes give completion. A definitive failure moves the attempt to repair once. |
| `TickDeadline`, `Expire` | Regular due scan and `deploy_checks::expired` | Expiration records a held verification rather than completion or repair. It cannot release dependent work. |
| `Handoff`, `IssueClosed` | Dependency handoff and issue sync guards | Only a committed pass releases a managed dependency, once. A terminal card or closed issue is not deploy-check evidence. |

The bounded model has one managed dependency, two required checks, and up to two attempts with one claim generation rollover each. A check is a logical receipt slot; the runtime can merge several machine receipts in one transaction or authorize a human receipt for its own slot. `exact` abstracts the conjunction of the permitted targets, authenticated observations, matching rollout and new boot, trusted SHA/ancestry, and matching executable digest. The post-claim read is a point-in-time observation; the model does not lock an external process between that sample and the database commit. Expiration abstracts the first outstanding absolute deadline; restart cannot extend it. The model has no deploy operation or arbitrary check execution, and does not establish the behavior of the Rust/PG implementation, health network, CI, or deploy script.

In the default case only clock passage, expiry, and post-commit handoff have weak fairness. Thus missing evidence ends the verification hold at its deadline rather than being assumed to pass. The separate timely case assumes exact evidence and successful probe results stay available, with fair observation, claim, revalidation, and completion before expiration. Handoff is then eventual, not merely permitted.

## TLC evidence

TLC 1.7.4, the repository checker with two jobs: **11/11 expected outcomes, 0 incomplete, 34.1 s**. The full two-attempt positive configuration reached 5,608 distinct states with no violation. The [chart](campaign-ledger-deploy-check.chart.mmd) uses the one-attempt configuration: 268 states, 1,088 steps, 11 labels and 17 arrows. It hides self-loops, denied/replayed inputs, revalidation bookkeeping and other steps that don't change the reader-visible state.

| Config suffix | Result and counterexample |
|---|---|
| (none), `Chart`, `Timely` | No violations. |
| `UntrustedObservation` | `ExactRolloutBeforeVerification`: arm → accept invalid rollout evidence. |
| `SkipRevalidate` | `CurrentWitnessRequiredAtSettlement`: arm → observe → claim → write a result without a current live read. |
| `OldClaim` | `OnlyCurrentUnexpiredClaimSettles`: arm → observe → claim → restart → claim again → revalidate → settle against the first claim. `OneResultPerTicket`: settle the first check, claim and revalidate the next, then record a conflicting result against the first ticket. |
| `LateReceipt` | `OnlyCurrentUnexpiredClaimSettles`: arm → observe → claim → revalidate → deadline arrives → write the late receipt anyway. |
| `OneCheck` | `AllChecksBeforeCompletion`: arm → observe → claim → revalidate → complete on the first of two required passes. |
| `RepairReplay` | `AtMostOneRepairPerAttempt`: arm → observe → claim → revalidate → commit failure → replay the receipt and increment repair again. |
| `EarlyHandoff` | `DependentsWaitForPassingCommit`: arm → hand off before verification commits. |
| `NoExpiry` | `ArmedAttemptSettles`: an observed and claimed attempt can remain active indefinitely when no remaining check is settled. |

The implementation acceptance boundary is the existing PostgreSQL deploy-check test and campaign handoff test: exact versus wrong evidence, duplicate and superseded claim results, failure counted once, expiry without release, and dependent handoff 0 before / 1 after the passing commit. The TLC outcomes above are not Rust test results.

To regenerate the reader-facing chart with the statechart skill and pinned TLC jar:

```sh
cd docs/statecharts/campaign-ledger
out=$(mktemp -d)
cat >"$out/view.mjs" <<'VIEW'
export const title = "Campaign ledger: verify a deployment before releasing dependent work";

export function state({ job }) {
  if (job.phase === "Passed") {
    return job.handoffs ? "Dependent work released" : "Verification committed";
  }
  if (job.phase === "Expired") return "Verification expired; work stays blocked";
  if (job.phase === "Repair") return "A definitive failure needs repair";
  if (job.due) return "Verification deadline reached";
  if (job.phase === "Observed") {
    return job.passed.length ? "One required check passed" : "Current deployment proved";
  }
  if (job.phase === "Claimed") {
    return job.passed.length ? "Remaining check claimed" : "First check claimed";
  }
  return job.phase === "Armed" ? "Waiting for approved rollout evidence" : "No managed check armed";
}

export function group({ job }) {
  if (job.phase === "Passed") return "Verified";
  if (job.phase === "Expired" || job.phase === "Repair" || job.due) return "Held";
  return "Waiting";
}

export function step(action, from, to) {
  if (state(from) === state(to)) return null;
  switch (action) {
    case "Arm": return from.job.phase === "Repair"
      ? "A new approved attempt is armed" : "A managed check is armed";
    case "Observe":
    case "ObserveExact": return "All intended targets prove the current rollout";
    case "Claim":
    case "ClaimPending": return "One current claim is recorded";
    case "Restart": return "The old claim is fenced after restart";
    case "Settle":
    case "SettlePassing": return to.job.phase === "Repair" ? "After live recheck, a definitive failure is committed once"
      : to.job.phase === "Passed" ? "After live recheck, all required passes are committed" : "After live recheck, one pass is committed";
    case "TickDeadline": return "The original deadline arrives";
    case "Expire": return "Expired verification is recorded without completion";
    case "Handoff": return "Dependent work is released after commit";
    default: return action;
  }
}

export const colors = { Waiting: "blue", Held: "orange", Verified: "teal" };
VIEW
statechart CampaignLedgerDeployCheck.tla --config CampaignLedgerDeployCheckChart.cfg --view "$out/view.mjs" --out "$out/chart"
```

The [expectation rows](../expected/campaign-ledger/CampaignLedgerDeployCheck.tsv) register every config with the repository TLC checker.

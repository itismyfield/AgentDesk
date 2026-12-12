# Self-hosted Rust CI runner

The **Rust tests build and plan** job uses the self-hosted `adk-wsl-rust` label
for pushes to main, manual dispatches, and pull requests from branches in this
repository. The workflow routes fork pull requests to `ubuntu-24.04`.
For same-repository PRs, the nextest scope and sweep workers, **Script checks runner**,
and its guards, census, contracts, contracts2, contracts3, and e2e shards use the `adk-test` label on gcp3.
Those jobs use `ubuntu-24.04` for fork PRs. Main uses `ubuntu-24.04` for nextest
workers and script checks. **Lint runner** in PRs and **Main lint and non-lib tests**
on main also use `ubuntu-24.04`.
The separate **Main non-lib tests** job uses the self-hosted `adk-wsl-lint`
label for main pushes and manual dispatches. It runs the non-lib tests and
doctests after lint succeeds.

## Fork workflow approval

**Only the repository owner may approve a fork workflow run.** Before approval,
the owner checks whether the PR changes any workflow file and reviews the
execution paths the run would use. Agents and automation, including
coordinators, implementation lanes, and PR babysitters, must never approve a
fork workflow run.

The repository's `all_external_contributors` setting puts external fork runs
that require approval on hold. GitHub grants approval capability to users with
repository write access and exempts certain trusted users. The owner-only rule
above governs how this repository uses that capability.

The checked-in `pull_request` runner condition compares the head repository with
the current repository. A host-side start hook also checks the event and
repository and permits push and manual dispatch only on the main branch. A
rejected event fails the hook and causes ordinary success-gated steps to skip.

An approved fork can supply changes to workflow code and runner selection.
GitHub's runner still evaluates conditions such as `if: always()` after a hook
failure. The approval review is therefore part of the trust boundary. The
start hook adds defense in depth. Runner services use the dedicated `adk-ci`
account and keep worktrees and build targets separate per runner. On gcp3 the
account has Docker access to start PostgreSQL for `adk-test`. Each runner's `.env`
sets a unique `POSTGRES_SERVICE_PORT` and `POSTGRES_SERVICE_CONTAINER`. Start and stop
require both settings on self-hosted runners. Hosted jobs default to port 5432
and container `agentdesk-postgres`.

See [GitHub's fork approval documentation](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/approve-runs-from-forks)
and [guidance for self-hosted runners](https://docs.github.com/en/actions/reference/security/secure-use#hardening-for-self-hosted-runners).

## Preinstalled tools and the CI cargo slot

Self-hosted jobs skip `taiki-e/install-action` when `scripts/ci/preinstalled-tool.sh`
finds the pinned version on the runner PATH. A missing tool or another version
falls back to install-action, as on hosted runners.

| Tool | Version | Host path | Installed by |
| --- | --- | --- | --- |
| cargo-nextest | 0.9.149 | `/home/adk-ci/.cargo/bin/cargo-nextest` | runner `install.sh prepare` (digest pinned) |
| just | 1.51.0 | `/usr/local/bin/just` (root, 0755) | release tarball, checked against its `SHA256SUMS` |

Check on the host: `sudo -u adk-ci /home/adk-ci/.cargo/bin/cargo-nextest nextest --version`
and `/usr/local/bin/just --version`. To bump a version, change the install step
and its `Check preinstalled` step together (`scripts/ci/preinstalled_tools_wiring.rb`
rejects a mismatch). Then install the new prebuilt binary on the host. Until the
host has it, jobs download it through install-action.

Both shims keep the last slots for CI according to `/etc/adk/cargo_ci_reserve`.
On WSL, `/etc/adk/cargo_slots` is 3 and `/etc/adk/cargo_ci_reserve` is 1.
CI can use all three slots. Lane builds share the first two slots even
after aging. To apply the [#8344 shim patch](../operator-patches/8344-cargo-ci-reserve.patch),
stage `cargo-shim/cargo` and `test_cargo_shim.py` from the lane skill's
`scripts/` under `lane/`, and `shim/cargo` from
`/usr/local/lib/adk-ci-runner/` under `wsl-runner/`. Run `git apply <patch-path>`
from the staging root.

- **DoD ④.** At 17:57 KST on 2026-12-04, two GCP runners were online and
  both WSL runners were offline. The [GCP landing build](https://github.com/itismyfield/AgentDesk/actions/runs/47285713037/job/144882047476)
  logged zero `machine cargo slots busy` waits. WSL lane and CI overlap remains unverified.
- **DoD ⑤.** After WSL restarts, run a landing PR CI build in the same WSL
  lock pool while two lane builds hold the shared slots and another lane
  has waited at least 30 minutes. With memory available, verify that CI takes
  slot 2 with zero `machine cargo slots busy` waits and that the aged lane
  starts only after a shared slot opens. Count `HEAVY_BUDGET` waits separately.

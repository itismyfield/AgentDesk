# Default dispatch status PATCH

Code revision `327d6052b0929ab59057a28d7014f03ac5d430ee` · Refs #8582

TLC explored 18 distinct states and found no violations of `TerminalPreserved`
or `SkippedHasNoEffects`. The [model](DispatchStatusPatch.tla) covers all five
stored statuses and the four request statuses handled by the generic status
branch. It counts admission to terminal effects as one modeled step. The
[chart](dispatch-status-patch.chart.mmd) groups the five statuses.

## Transitions

| Model action | Default PATCH behavior | Code |
| --- | --- | --- |
| `Apply` | A different status can replace `pending` or `dispatched`. The transaction checks the allowlist, then PostgreSQL requires the row to match the observed status. An applied transition may run terminal effects and publishes `task_dispatch_updated`. | `src/server/routes/dispatches/crud/status_patch.rs:19`, `src/dispatch/dispatch_status.rs:540`, `src/db/auto_queue/run_owner_guard/writes.rs:245`, `src/db/auto_queue/run_owner_guard/writes.rs:272`, `src/dispatch/dispatch_status.rs:603`, `src/dispatch/dispatch_status.rs:897`, `src/server/routes/dispatches/crud/status_patch.rs:51` |
| `RejectTerminal` | A report requesting a different status for a terminal dispatch yields HTTP 409. The handler logs the reported dispatch and the card's latest dispatch. The report makes zero writes, runs zero terminal effects and publishes zero success events. | `src/dispatch/dispatch_status.rs:540`, `src/server/routes/dispatches/crud/status_patch.rs:56`, `src/server/routes/dispatches/crud/status_patch.rs:75`, `src/server/routes/dispatches/crud/status_patch.rs:85`, `src/server/routes/dispatches/crud.rs:413` |
| `SameStatus` | The default allowlist excludes the requested status. The handler returns the existing dispatch with HTTP 200 and records zero writes, terminal effects and success events. | `src/server/routes/dispatches/crud/status_patch.rs:24`, `src/dispatch/dispatch_status.rs:540`, `src/server/routes/dispatches/crud/status_patch.rs:82`, `src/server/routes/dispatches/crud/status_patch.rs:109` |

The model treats the conditional write and its effects atomically. If the row
changes between the transaction read and the UPDATE, the equality predicate
can yield zero rows. The default handler then reads the current row. A missing
row yields HTTP 404, a matching status yields HTTP 200, and an existing row with
a different status yields HTTP 409. The post-write effects require an affected
row, including the post-commit constraint-release wake.

## PATCH entry points

All variants enter at `src/server/routes/domains/ops.rs:98` and validate the
request at `src/server/routes/dispatches/crud.rs:224`.

| Request | Route branch | Persistence and effects |
| --- | --- | --- |
| Generic status PATCH with omitted `allowed_from` | `src/server/routes/dispatches/crud.rs:332` | `src/server/routes/dispatches/crud/status_patch.rs:19` supplies the default gate to `src/dispatch/dispatch_status.rs:1132`. |
| Generic status PATCH with explicit `allowed_from` | `src/server/routes/dispatches/crud.rs:332` | `src/server/routes/dispatches/crud/status_patch.rs:20` forwards the caller's list verbatim. Zero rows retain the existing conflict and missing-row responses at `src/server/routes/dispatches/crud/status_patch.rs:39`. |
| `status: completed` with optional result or `allowed_from` | `src/server/routes/dispatches/crud.rs:260` | The route checks review verdicts, completion sources and an explicit list. `src/server/routes/dispatches/crud.rs:310` calls the completion finalizer, which uses its existing write and completion policy path at `src/dispatch/dispatch_status.rs:1081` and `src/dispatch/dispatch_status.rs:1256`. |
| Result only | `src/server/routes/dispatches/crud.rs:334` | `src/server/routes/dispatches/crud.rs:619` writes the result, records its audit event and reconciles eligible terminal phase gates. The response publishes the updated dispatch. |
| Neither status nor result | `src/server/routes/dispatches/crud.rs:342` | The route loads and publishes the current dispatch. |

Category ① PG regression `dispatch_status_patch_without_allowed_from_preserves_terminal_pg`
at `src/server/routes/api_transport_tests.rs:32` sends a late failure through the
real PATCH route and checks that the stored status, result and timestamps are
preserved and that the report produces no audit event or success broadcast.

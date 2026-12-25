# Personal integration state machines (#10109)

Baseline: `eb13df9a04a1b49e4d6bee3d711e9aa39f2d1e38`. See the [owner contract, §§1 and 5](https://github.com/itismyfield/AgentDesk/issues/10102#issuecomment-7936509901) and [setup and privacy boundary](../../personal-integrations.md).

`atomic-write` models publication versus observation; `outbox-transaction` models durable work alongside a domain write. Neither has the incremental Google token/410 or the EventKit side effect between a durable claim and its acknowledgment. These two bounded models cover those boundaries without changing the existing models.

## Transitions, code and entrypoints

| Model/action | Production entry and implementation (file:line) | Observable rule |
|---|---|---|
| Calendar: Init / NoPoll | `src/server/routes/calendar.rs:63`; `src/db/integration_sync.rs:169` | Only a qualifying owner GET after the 60-second threshold asks for a refresh; time passing, an anonymous view or another source filter does not fetch Google. |
| Demand / SingleWriter | `src/services/google_calendar/mod.rs:13`; `src/db/integration_sync.rs:26` | At claim time the same device must still have a valid owner session. One database row and a fenced epoch authorize a worker; all other starts return before OAuth or HTTP. |
| Advance | `src/services/google_calendar/client.rs:143`; `src/services/google_calendar/sync.rs:53` | Initial and incremental requests keep the same options. Intermediate pages, cancellations and page tokens are private staging, never the visible generation. |
| Commit / AtomicPublication | `src/services/google_calendar/sync.rs:116`; `src/db/integration_sync.rs:93` | All completed pages update rows, remove cancellations and publish the last token in one transaction. Notifications contain neither title nor body. |
| InvalidToken | `src/services/google_calendar/sync.rs:127`; `src/db/integration_sync.rs:54` | A 410 clears only the invalid token. The already committed generation remains available as stale until the complete replacement is promoted. |
| Expire / RejectLate | `src/db/integration_sync.rs:73`; `src/db/integration_sync.rs:104`; `src/db/integration_sync.rs:106` | HTTP error/timeout, lost lease or partial page cannot overwrite newer data or a newer token. Failure unlocks the next eligible owner read; no timer initiates sync. |
| Reminders: Init / Queue | `src/server/routes/my_tasks.rs:276`; `src/server/routes/my_tasks.rs:309`; `src/server/routes/my_tasks.rs:344`; `src/db/my_tasks.rs:217` | Owner create, edit and delete atomically commit pending task, immutable desired/baseline, command and wake-up; replaying an idempotency key does not enqueue again. |
| Claim | `src/server/worker_registry/registry.rs:274`; `src/services/reminders/mod.rs:7`; `src/services/reminders/worker.rs:230`; `src/db/my_tasks.rs:390` | Only the designated capable Mac runs the worker. Database lease, single local helper, screen session and Full Access are all required. Offline/missing authority leaves existing commands pending. |
| ApplyCreate / AppliedReply | `sidecars/reminders-bridge/Sources/RemindersBridge/main.swift:199`; `sidecars/reminders-bridge/Sources/RemindersBridge/main.swift:276`; `src/services/reminders/worker.rs:180`; `src/db/my_tasks.rs:421` | Persist executing before sending. A fresh request can write once and confirm by reading the real device; a repeated terminal settlement has no effect. |
| Crash / ProveMarker / Resolve | `sidecars/reminders-bridge/Sources/RemindersBridge/main.swift:103`; `sidecars/reminders-bridge/Sources/RemindersBridge/main.swift:223`; `src/db/my_tasks.rs:390`; `src/db/my_tasks.rs:421` | After lost acknowledgment only read-back is allowed. A verified unique surviving marker may settle an existing create; missing/duplicate identifiers or failed refresh never authorize a new write. |
| Edit / MacEdit / Compare | `src/db/my_tasks.rs:314`; `sidecars/reminders-bridge/Sources/RemindersBridge/main.swift:116`; `sidecars/reminders-bridge/Sources/RemindersBridge/main.swift:243`; `src/db/my_tasks.rs:494` | Keep the original baseline across offline time. Device divergence preserves the device and records changed_on_device. Failed but optimistic values are corrected on the next complete snapshot; failed commands never auto-retry. |
| Notification / fallback / view | `sidecars/reminders-bridge/Sources/RemindersBridge/main.swift:303`; `src/services/reminders/worker.rs:275`; `src/services/reminders/worker.rs:159`; `src/server/routes/my_tasks.rs:103`; `src/db/my_tasks.rs:117` | EventKit notifications and 300-second comparison enter the same reconciler. An unavailable bridge is not an empty snapshot. Status requires both a registered heartbeat and a held integration advisory lock; identical snapshots do not rewrite rows. |
| QueueDelete / DeleteReceipt / LostDelete / MissingIdentifier | `sidecars/reminders-bridge/Sources/RemindersBridge/main.swift:116`; `sidecars/reminders-bridge/Sources/RemindersBridge/main.swift:243`; `src/db/my_tasks.rs:448`; `src/db/my_tasks.rs:603` | Only a fresh successful removal with subsequent device read-back is a receipt. Disappearance of a local identifier after a crash cannot mark deletion done or authorize a replay. |
| Committed change notices | `migrations/postgres/20261224160139_calendar_my_tasks.sql:35`; `migrations/postgres/20261224160139_calendar_my_tasks.sql:144`; `migrations/postgres/20261224160139_calendar_my_tasks.sql:166`; `migrations/postgres/20261224160139_calendar_my_tasks.sql:184` | The migration owns all dashboard notices. No changed rows means no Google event; many changes in one sync fold into one calendar hint. Payloads contain no credential, title or body. |

## Bounded checks

| TLC configuration | Result |
|---|---|
| CalendarSync | 36 distinct states; invariants AtomicPublication, SingleWriter and NoPoll hold |
| CalendarSyncPartial | Expected counterexample to AtomicPublication, 3 distinct states |
| ReminderCommand | 72 distinct states; UniqueCreation, DeviceWins and ConfirmedDelete hold |
| ReminderCommandReplay | Expected counterexample to UniqueCreation, 11 distinct states |
| ReminderCommandGuessDelete | Expected counterexample to ConfirmedDelete, 45 distinct states |

The models bound request generations and device operations; they do not certify OS permissions, callback delivery, real token issuance or atomicity of an Apple service. In particular EventKit has no compare-and-set primitive spanning AgentDesk and a second device: preflight refresh and post-save read-back are checked without claiming a cross-device transaction. Prior device changes and ambiguous reads must not be retried as fresh commands.

## Existing regression module

* `src/server/routes/release_notes.rs:341` retains the older note and projects its original period end without its body.
* `src/server/routes/release_notes.rs:483` exercises CRUD, idempotency/revision, ETag, unauthorized and offline views.
* `src/server/routes/release_notes.rs:658` exercises 100 concurrent GETs, no demand, wrong/missing/revoked sessions and retained stale data.
* `src/server/routes/release_notes.rs:869` exercises atomic multi-page reads, cancellation, failure, 410, no-op writes and fencing.
* `src/services/google_calendar/client.rs:299` exercises the HTTP client: request tokens, paging, 410 and zero-length events.
* `src/server/routes/release_notes.rs:1235` exercises reassignment exclusion, same ID recovery, offline operations, device-wins and unchanged snapshots.

Full Rust/HTTP and live owner-device checks remain separate. Use a dedicated test account on the Mac mini to confirm create/complete/delete, a device edit, offline/reconnect and the unique command marker after a forced loss of acknowledgment; never infer live success from a model or fixture.

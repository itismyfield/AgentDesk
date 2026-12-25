key: session-lifecycle-codex-pending-source
| `session-lifecycle` Codex pending source (#8959) | `002ea6f58c` | Before breaks `PendingBinds`: a rollout written after the first hook stays unbound until another hook | After binds it on the source tick; see [report](session-lifecycle/codex-pending-source.report.md) |

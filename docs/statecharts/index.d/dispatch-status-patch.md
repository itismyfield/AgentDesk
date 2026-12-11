key: dispatch-status-patch
| `dispatch-status-patch` | `327d6052b0` | Late failure PATCH could overwrite a completed dispatch and run terminal effects. | The default status PATCH preserves terminal statuses and skips same-status writes. [Report](dispatch-status-patch/dispatch-status-patch.report.md) |

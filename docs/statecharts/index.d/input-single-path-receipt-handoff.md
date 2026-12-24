key: input-single-path-receipt-handoff
| `input-single-path` receipt handoff across restart (#8289) | `e1ef00a08500e1e2b4e6b040bdd0446873e4ff06` | Before: a receipt-pending native row, or one marked before its result committed, holds boot after restart | `NativeReceiptRestart` 3cfg: GREEN 1, expected RED 2; see [report](input-single-path/receipt-handoff.report.md) |

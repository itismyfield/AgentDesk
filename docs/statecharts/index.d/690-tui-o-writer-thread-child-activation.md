key: 690-tui-o-writer-thread-child-activation
| `tui-o-writer` thread child activation (#8118 O-b, #8705 L1①c) | `870c5ce84b` | Before: old body can still post; boot mutant loses initialized membership | After: retire old input without replay, exact recorded-child boot, then a current input can be posted once. Current routine fence stays separate. [Report](tui-o-writer/thread-active.report.md) |

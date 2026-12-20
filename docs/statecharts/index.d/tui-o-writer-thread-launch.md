key: tui-o-writer-thread-launch
| `tui-o-writer` new thread launch (#8118 S1) | `84678bfa2d` | Without early registration the hook can miss the launch source | Register the pane before the first input. The thread writer owns body delivery. [Model and limits](tui-o-writer/thread-launch.report.md). |

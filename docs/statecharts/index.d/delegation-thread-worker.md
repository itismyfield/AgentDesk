key: delegation-thread-worker
| Same-identity delegation thread worker (#8540) | `8715b7a4ce` | Starting before the target is recorded can run one request twice. | One origin opens one child thread, records it before the first input, refuses nested delegation and stops only the child. See [report](input-single-path/delegation-thread-worker.report.md). |

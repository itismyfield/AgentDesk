key: inflight-lock
| `inflight-lock` (#8626) | `92c3b38422` + #8626 | An inflight caller can acquire a sidecar inode that has been replaced at the path. | Both acquire modes verify the Unix file identity after locking. Nonblocking contention returns immediately and repeated replacement reaches the eight-attempt limit. [Report](inflight-lock/inflight-lock.report.md) |

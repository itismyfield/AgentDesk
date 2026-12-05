key: record-lock
| `record-lock` (#8626) | `de266a1f39` + #8626 | A waiter can lock an unlinked inode while the path names a replacement. | The post-flock identity check retries stale handles and reports an error at the attempt limit. [Report](record-lock/record-lock.report.md) |

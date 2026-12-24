key: 691-input-single-path-admission-receipt-cap
| `input-single-path` V2 admission receipt budget (#8905) | `d2123a75c2` | Before: an overflow could evict the receipt of an input still queued or retained; a whole-digest check missed a ticket split by an older snapshot | `AdmissionReceiptCap` 3cfg: GREEN 1, expected RED 2. [Report](input-single-path/admission-receipt-cap.report.md) |

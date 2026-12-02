key: 752-input-single-path-pre-key-hold-cap
| `input-single-path` 키 전 보류 10분 상한 (#8459 S3) | `84678bfa2d` | Before: 비정상 보류 선두가 상한 없이 남아 `HeldFrontLeaves` RED. 턴 시간을 세는 뮤턴트는 `ClockCountsOnlyAbnormal`·`RetainOnlyAtCap`, 회수 없는 뮤턴트는 `NoSendAfterRetain` RED | 비정상 보류 10분에 보관·안내 1회로 GREEN. 활성 턴 중 시계 정지, 재시작 뒤 시계 유지. [보고서](input-single-path/pre-key-hold-cap.report.md) |

key: 770-turn-mailbox-delete-ownership
| `turn-mailbox` 공통 Discord 정리의 삭제 전 소유권 재확인 (orphan drain) | `d5e602e4a4`, #7651·#9307에서 다시 맞춤 | Before: O 채널에서 대기 시작·묶인 notice가 가리키는 메시지 삭제, 읽기 실패를 부재로 접어 삭제. 옛 중계 행이 사라져 읽기 사이의 두 단계 인계 창도 닫힘 | `DeleteOwnership` 6cfg: `AfterS1b`·`SequentialReadWindow` GREEN, 기대 RED 4. [보고서](turn-mailbox/delete-ownership.report.md) |

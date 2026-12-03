key: 575-routine-run-adopted-thread
| `routine-run` 채택된 결과 스레드의 다음 실행 (#8372 S2) | `97439939b77b5888ebe1beb4e804d7cee7280baa` 위의 S2-4 | Before: Committed·parked·dormant·resume fence·실행 중 commit 에서 게시가 거절되고, 사람 selector·경계·canonical 행·호스트 기억이 바뀌고, 저장 안 된 스레드에서 시작함 | 40cfg: GREEN 12 / 기대 RED 28. [모델 보고서](routine-run/routine-adopted-thread.report.md) |

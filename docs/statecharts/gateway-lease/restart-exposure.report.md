# #8487 재시작 동안 입력·공지·원본 반응

기준 코드: `d94e44667ebce8306f8f7781b1dbb2a34009bb36`. [전이 요약](restart-exposure.chart.mmd)은 세 모델의 사용자 관측 상태를 합친 그림이다. 유휴 전이와 영속 상태가 바뀌지 않는 조회 재시도는 그림에서 생략했다. 시간 간격과 재시작 횟수는 구현과 무관하게 변경하지 않는다.

| 모델 | 관찰과 경계 | 반례 |
|---|---|---|
| [GatewayLease](GatewayLease.tla) | `LocalDeferred → ForeignBeforeCommit`에서 이미 읽은 것으로 표시하지 않고 안내 없이 원본을 남긴다. 확인 불가는 동일 상태가 아니며, durable 접수 뒤에만 체크포인트와 인수 수가 전진한다. 초기 Foreign과 기존 handback도 유지한다. | `LateRefusal`: `NoForeignRefusal`. `LateCheckpoint`: `UnreadSourcePreserved`. |
| [WriterWake](../tui-o-writer/WriterWake.tla) | 앵커와 nonce는 같은 논리 episode의 관측 표현 두 개다. Unknown과 ReplayPending은 증거가 아니다. 이미 게시된 옛 PG 행은 슬롯에서 정산하며, fence를 넘었거나 키가 검증되지 않은 행은 새 게시권을 주지 않는다. 현재 home만 Prepared를 생성·소비하며, ACK 유실 뒤에는 exact 게시 이력을 보아야 정산된다. 이력이 읽히지 않는 경우에는 진척 대신 중복 금지 조건만 검사한다. | `WithoutProof`·`StaleHome`: `RestartNoticeVerified`. `SplitKey`·`Repost`: `RestartNoticeOnce`. |
| [NativeCompletionRecord](../input-single-path/NativeCompletionRecord.tla) | 바로 실행된 원본과 큐에서 승격된 원본을 포함한다. 정확한 본문과 영수증, `ViewOwed`가 확보된 뒤에는 Discord 반응 ACK와 무관하게 행의 보관을 허용한다. ACK를 잃어도 같은 의무로 재검사한다. 읽을 수 없는 원본이나 다른 봇/후속 소유자의 마커는 새 완료 반응의 근거가 아니다. | `ArchiveBeforeReceipt`: `RestartViewReceiptBeforeArchive`. `ArchiveWithoutView`: `RestartViewOwedBeforeArchive`. `Unfenced`: `RestartViewSuccessorUntouched`. |

기존 [WriterWakeTransient](../tui-o-writer/WriterWakeTransient.cfg), [TurnPresence](../turn-presence/TurnPresence.tla), [InputOwnershipConsumedWaiting](../input-single-path/InputOwnershipConsumedWaiting.tla), [TurnView](../turn-view/TurnView.tla)의 계약은 그대로 둔다. 권한 복귀와 외부 확인이 계속 미뤄질 수 있는 경우에는 성공을 가정하지 않는다. 유한한 재시작 및 활성 상태의 공정한 재확인은 liveness의 전제다. PG·Discord 실환경 동작이나 Rust 시험의 성공을 모델 결과로 대신하지 않는다.

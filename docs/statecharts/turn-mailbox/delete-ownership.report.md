# 공통 Discord 정리의 삭제 전 소유권 재확인 (orphan drain)
<!-- doc-path-refs: removed src/services/discord/startup_reclaim.rs -->

코드 기준: 처음 모델은 `d5e602e4a46bb66850c2599fa4469a27ac640c3f`과 S1b 커밋(E1·E2 배선)에 맞춘 것이다. #7651에서 옛 Discord 중계와 함께 startup reclaim(E1), 턴 행·종료 기록·중단 표식(IF·TM·AM), 응답 앵커(RA)가 사라져, 이 보고서를 담은 커밋의 코드에 맞춰 다시 그렸다. #9307에서 폐기된 큐 카드의 저장·복원 코드가 사라져 큐 카드(QCm·QCd)와 게이트(E4E5)도 모델에서 뺐다.

## 질문

O·Unknown 도달 채널에서 orphan drain(E2)이 대기 시작(PS)·묶인 notice(BN)가 아직 가리키는 메시지를 지우는가? 읽기 실패를 부재로 접어 지우는가? Legacy 채널은 이 판정을 건너뛰는가?

## 모델

메시지 하나, 소비자 E2.

| 값·전이 | 코드 |
|---|---|
| `reach`(Legacy·O·Unknown) | `src/services/tui_o/cutover/channel_gate/cleanup_reach.rs` |
| `Judged` | `src/services/discord/delete_ownership.rs` `delete_permitted` |
| `Visit` | `src/services/discord/status_panel_orphan_store.rs` `drain_one` |
| `Check` (PS → BN) | `src/services/discord/delete_ownership.rs` `recheck` |

가정: 소유자 없는 메시지를 새로 가리키는 생산자는 없다. 한 번의 동기 판정(await 없음) 안에서 읽기 사이에 생산자 단계는 `MaxEnv`개까지다. 다른 간격은 제한이 없다.

## 결과 (TLC 1.7.4, `scripts/ci/statecharts_tlc.py`)

| cfg | 깨진 규칙 | 뜻 |
|---|---|---|
| `Before` (Active 없음) | NoOwnedDelete, UnreadableNeverDeletes | 마지막 확인이 없으면 대기 시작이나 notice가 가리키는 메시지를 지우고, 읽기 실패도 지운다. 그림은 이 설정이다 |
| `AfterS1b` (현재 코드) | - | 220 상태. Legacy 채널은 판정을 건너뛴다(LegacyUnchanged) |
| `FailedAsAbsent` | NoOwnedDelete, UnreadableNeverDeletes | 읽기 실패를 부재로 보는 변이 |
| `KnownLegacyAsOReach` | LegacyUnchanged | Legacy 채널에도 판정을 쓰는 변이 |
| `LastRecheckDropped` | NoOwnedDelete, UnreadableNeverDeletes | 마지막 재확인을 지운 변이 |
| `SequentialReadWindow` (MaxEnv 2) | - | 턴 행이 사라져 notice↔행 인계가 없다. 전에 이 설정이 드러내던 읽기 사이의 창은 닫혔다 |

## 범위 밖

- 메시지 둘·턴 둘은 이 모델에 없다.

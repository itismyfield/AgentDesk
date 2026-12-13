# 공통 Discord 정리의 삭제 전 소유권 재확인 (S1b: E1·E2)

코드 기준: base `a24c4afea8bd85bf8c0ff1a0f0f1f349104fa31d` 위 판정 부품 커밋 `d5e602e4a46bb66850c2599fa4469a27ac640c3f`과 이 모델을 담은 S1b 커밋(E1·E2 배선). 모델 주석의 `startup_reclaim.rs`·`status_panel_orphan_store.rs` 좌표는 S1b 커밋 기준이다.

## 질문

O·Unknown 도달 채널에서 startup reclaim(E1)과 orphan drain(E2)이 어떤 재료(TM·PS·AM·IF·QCm·QCd·RA·BN)가 아직 가리키는 메시지를 지우는가? 읽기 실패를 부재로 접어 지우는가? Legacy 채널은 Before와 같은 범위를 읽는가?

## 모델

메시지 하나, 소비자 E1·E2, 그리고 이 조각에서 바꾸지 않는 E4E5(큐 카드 게이트, 현재 정책).

| 값·전이 | 코드 |
|---|---|
| `reach`(Legacy·O·Unknown) | [`channel_gate::cleanup_reach` L16–41 (historical)](https://github.com/itismyfield/AgentDesk/blob/d5e602e4a46bb66850c2599fa4469a27ac640c3f/src/services/tui_o/cutover/channel_gate/cleanup_reach.rs#L16-L41) |
| `Active`, `ExtentOf` | `delete_ownership.rs:50-60`(extent_for), `:76-93`(delete_permitted) |
| `CheckHead` / `CheckIf` / `CheckTail` | `delete_ownership.rs:115-133` / `:135-151` / `:154-183` |
| `E1Plan` | `startup_reclaim.rs:116-177`(스캔 계획), `:280-349`(정리), 마지막 판정 `:312-321` |
| `E2Snap` | `status_panel_orphan_store.rs`의 `drain_with`(접힌 첫 읽기 `load_inflight_state`, 기존 판정, 삭제 직전 마지막 판정) |
| `GateRelease`(E4E5, 바꾸지 않음) | `placeholder_controller/queued_card_gate.rs:113-165` |
| `Publish` 인계 쌍 | PS→IF, PS→RA, IF→BN(`turn_orchestrator/followup/attempt.rs:15-27`), BN→IF(`intake_turn/placeholder_handoff.rs:48`), IF→QCm(`intake_turn/race_loss.rs:411-413`), QCm→IF, QCm→QCd, IF→AM, IF→TM |
| `Restart` | TM·RA 소실, QCm은 QCd에서 다시 읽음 |

가정: 생산자는 이미 소유된 메시지만 넘겨받는다(설계 r2 5절). 한 번의 동기 판정(await 없음) 안에서 읽기 사이에 생산자 단계는 `MaxEnv`개까지다. 다른 간격은 제한이 없다.

## 결과 (TLC 1.7.4, `scripts/ci/statecharts_tlc.py`)

| cfg | 깨진 규칙 | 뜻 |
|---|---|---|
| `Before` (Active 없음) | NoOwnedDelete, UnreadableNeverDeletes | E2가 첫 읽기만 보고 BN 등이 가리키는 메시지를 지운다. inflight 읽기 실패를 부재로 접어 지운다 |
| `AfterS1b` (Active E1·E2) | - | 81만 상태. Legacy 채널은 Before 범위 그대로(LegacyUnchanged) |
| `FailedAsAbsent` | NoOwnedDelete, UnreadableNeverDeletes | 읽기 실패를 부재로 보는 변이 |
| `KnownLegacyAsOReach` | LegacyUnchanged | Legacy 채널에 O 범위를 쓰는 변이. 시험 T0 뮤턴트와 같다 |
| `LastRecheckDropped` | NoOwnedDelete, UnreadableNeverDeletes | E2 마지막 재확인을 지운 변이. 시험 T5 뮤턴트와 같다 |
| `SequentialReadWindow` (MaxEnv 2) | NoOwnedDelete | 기록용. 판정이 IF를 읽은 뒤 BN→IF 인계와 BN 해제가 둘 다 일어나면 놓친다 |

## 범위 밖

- E4E5(S2)와 E6(S3)의 새 판정, NoSilentLoss·NoMisSettle·Observability 규칙, 메시지 둘·턴 둘은 다음 조각에서 더한다.
- `SequentialReadWindow`의 창은 한 번의 동기 파일 읽기 사이에 턴 시작과 종료가 모두 끝나야 열린다. 순서 보장 증명이나 효과 직전 단일 잠금은 후속이다.

# #8201 herdr 입력 보류 표지 상태 모델 (개정 5)

코드 SHA: `934a49997e95ffb0d54ae8eed2d7653ea6c1e4bf` (origin/main, 2026-11-16). 설계: [8201-herdr-input-hold.design.md](../../design/8201-herdr-input-hold.design.md). 개정 5는 xh 재리뷰 4(P1-1 in_flight 영구 보류와 DoD 충돌, P2-1 receipt 창의 미래 정보 의존)를 코디네이터 결정에 따라 반영했다. 설계 계약의 모델 검증이며 Rust 구현·운영 결과가 아니다. 기존 `HerdrBusyInput.tla`와 그 cfg는 바꾸지 않았다.

## 범위

살아 있는 Bound 실행 하나에서 불확실하게 끝난 입력과 그 뒤 입력을 다룬다. `SecondHold`에서는 같은 실행에 두 번째 보류가 생긴다. 표지 기록(재시작에도 남음)과 프로세스 메모리, 입력창·stash·transcript의 실제 상태(환경), 판정기가 보는 관측(`Shown`)을 분리했다. 값 범위는 설계 1장 전수표에서 가져왔다.

v2 보류는 결과를 모르는 `in_flight`에서 시작한다. `hold()`가 `send_outcome=in_flight`·`unsent_proof=none`을 먼저 기록하고, 쓰기가 붙여넣기 키 → Enter 키 → 결과 기록(원자적)을 지난다. 개정 5부터 규칙 7(판독 가능한 빈 입력창, digest 없음, 미전달 증거 없음, 창 경과)은 보류를 **유지하지 않는다**. 그 보류의 알림 row를 먼저 확보한 뒤 "전달 미확인"(`unconfirmed`)으로 해제한다. 원 입력을 다시 보내지 않고 키도 보내지 않는다.

| 모델 요소 | 코드·설계 대응 |
|---|---|
| `hold` / `reserved` | W1 `hold` 파일 / W4 `readiness::reserve`의 `Entry.pending`(재시작 시 `Boot`가 지움, P5) |
| `sendStep` / `writer` | 설계 3.1 `send_outcome`. `held`·`pasted`·`entered`는 모두 표지에서 `in_flight`이고, `recorded`는 최종 결과다. `writer`는 표지를 만든 `write`가 살아 있으며 composer 잠금을 쥐고 있음(메모리, A16) |
| `PasteKey` → `EnterKey` → `RecordOutcome` | `first_input.rs` `write`: 붙여넣기, Enter, `InputRun` 결과를 받은 뒤 `send_outcome`·`unsent_proof`를 한 번에 기록 |
| `unsentProof`, `cleanup`, `unclear`, `intent`, `enqueued` (표지에 남음) | 설계 3.1 `unsent_proof`(단조), `cleanup_phase`(이전 정책의 기록. 현행 코드는 `none`만 쓰고 정리 진행은 `residue`가 기록한다), `unclear_passes`, `notice_intent_at`, `notice_enqueued_at` |
| `keysSent`, `clearReceipt`, `lock`, `watch`, `trigger` (메모리) | 이 프로세스에서 지움 키를 보냄, 정리 단계에서 빈 입력창을 본 뒤 receipt 창이 지남(규칙 5b), 해제 단위의 composer 잠금, 근거 변화 감시, 판정 예정 |
| `ReceiptWindow`, `ClearReceiptWindow` | 시간만 본다. transcript 기록이 아직 오는 중인지(`landed = pending`)는 판정기가 알 수 없으므로 창 경과의 조건이 아니다(개정 5, 리뷰 P2-1) |
| `ReleaseUnconfirmed` | (이전 정책 설명) 규칙 7과, 정리 단계(`clearing`)에서 비었는데 우리 키로 비운 것이 확인되지 않은 5b. 현행 코드는 receipt 만료와 안내 확보 뒤 화면과 상관없이 해제한다. 지움 키가 남긴 자기 프레임은 정리 근거(`herdr_input_leftovers`)로 넘겨 다음 입력과 그 감시가 지운다. TLC 모델은 이 정리 근거의 수명을 다루지 않는다: 알림 의도 → enqueue → 확보 기록 → 해제 단위(`Settle("unconfirmed")` → `Unlink`) |
| `holdId`, `rows`, `sentFor` | 보류 identity, outbox 영구 dedupe row(키별), 보류별로 만들어진 알림 row 수 |
| `overtaken` (유령 변수) | 원 입력이 나중 입력보다 늦게 pane에 닿았음 |
| `StartBefore` | main R1/R2 `not_held` 거절 → Opaque start failure 2회 → retained |
| `Paste` / `BusyInject` | `when_idle`(쓰기가 끝났고 표지·예약·잠금이 없으며 기존 분류기에서 빈 입력창) / busy 주입(표지를 읽지 않음) |
| `Existing` / `Shown` | 기존 분류기 / 판정기: 판독 가능 관문(stash 보이면 Unread)을 지난 본문은 그대로 넘겨 정확 일치 검사까지 감 |
| `Keep` → `Arm` | 판정이 보류를 유지한 뒤 감시를 등록하기까지의 틈. `missed`는 그 틈(알림 enqueue 등)에 근거가 바뀌었음. `Arm`은 판정이 쓴 근거와 비교해 바뀌었으면 곧바로 다시 판정한다(설계 3.5, A6) |
| `Resolve` | 설계 3.3 규칙 1~9. 쓰기가 잠금을 놓은 뒤(`~Writing`)에만 돈다. `in_flight`는 Enter가 갔을 수 있는 것으로 본다(`EnterMayNow`) |
| `Bump` → `EnqueueNotice` → `RecordEnqueued` | 판정 실패 계수, 한도에서 알림 의도 기록(①) → 보류 키로 enqueue(②, 실패 가능 `EnqFail`) → row 확보 기록(③). 셋은 따로 전이하고 그 사이에 재시작이 끼어들 수 있다 |
| `PersonSubmitsOurs` | 지우기 기록 뒤 키 전에 사람이 우리 글에 Enter(`personSubmits`) |
| `Unhold` | 모든 표지 삭제가 지나는 한 곳. 잔여물(입력창의 우리 글·고친 글, stash)을 실제 상태로 계산 |

## 규칙

- Safety:
  - `OriginalAtMostOnce`, `NoPasteOverResidue`, `NoHumanTextDeleted`, `NoReleaseOnResidue`, `UndeliveredIsTrue`, `DeliveredIsTrue`, `NoticeAtMostOnce`(보류마다 row ≤ 1)
  - 개정 5에서 추가:
    - `UnconfirmedNoticed`: "전달 미확인" 해제에는 그 보류의 알림 row가 있다. `NoticeAtMostOnce`와 합치면 정확히 1개다.
    - `OriginalNotOvertaken`: 원 입력이 나중 입력보다 늦게 닿지 않는다.
  - S1에서 추가(리뷰 5 P1-1): `UnconfirmedNoticeGuides`: "전달 미확인" 해제의 알림 row 문구가 원 입력이 전달되지 않았을 수 있다는 것과 다시 보내라는 안내를 담는다. row는 보류마다 한 번만 쓰이므로(`guided`는 enqueue 때 정해짐) 문구는 처음 쓰인 이유(`noticeWhy`: 보류 유지·미확인 해제)와 무관해야 한다.
- Liveness:
  - `HoldEventuallyReleased`
  - `HoldReleasedOrNoticed` = `hold ~> (~hold ∨ 이 보류의 알림 row ≥ 1)`(보류 단위). 판독 불가·사람 글·v1처럼 증명할 수 없는 보류에 대한 종결 계약이다.
  - `ReadableOursCleaned`
  - `LaterInputStarts`
- 공정성: `Resolve`·`EnqueueNotice`는 `trigger`가 있을 때만 가능하다. 시작, 근거 변화 Wake, row 확보 전 자체 재시도, 부팅 뒤 front 재구동이 `trigger`를 만든다. `RecordEnqueued`는 대기 중인 Wake를 지우지 않는다. 환경 회복, 쓰기의 세 단계, 시스템 동작에는 weak fairness를 둔다. `PersonTypes`·`PersonEdits`·`PersonStashSubmit`·`PersonSubmitsOurs`·`LoadSpike`·`Crash`·enqueue 실패에는 두지 않는다.
- 창: 정착 창은 붙여넣기 키 뒤, receipt 창은 Enter 키 뒤에 시작한다. 쓰기가 없으면(결과 기록 뒤이거나 재시작으로 쓰기가 죽은 뒤) 표지 기록 시각부터 잰다. 정리 뒤 receipt 창은 정리 단계에서 빈 입력창을 처음 본 뒤에 시작한다. 어느 창도 transcript가 아직 오는 중인지 알지 못한다.

## 설계안 차트 (`HerdrInputHoldFixed`)

```mermaid
---
title: "이슈 8201: 불확실 Enter 뒤 남은 입력 보류 표지 (개정 5)"
---
stateDiagram-v2
  state "Legend" as legend {
    lg0: held
    lg1: released
  }
  class lg0 yellow
  class lg1 teal
  s0: 보류(in_flight, 키 전, 쓰기 진행): 입력창 빔 #183; 정착 창 안 #183; receipt 창 안
  s1: 보류(in_flight, 붙여넣기 뒤, 쓰기 진행): 붙여넣기가 아직 안 그려짐 #183; 정착 창 안 #183; receipt 창 안
  s2: 보류(in_flight, Enter 뒤, 쓰기 진행): 붙여넣기가 아직 안 그려짐 #183; 정착 창 안 #183; receipt 창 안
  s3: 보류(in_flight, 붙여넣기 뒤, 쓰기 진행): 우리 붙여넣기가 입력창에 남음 #183; 정착 창 안 #183; receipt 창 안
  s4: 보류(in_flight, Enter 뒤, 쓰기 진행): 붙여넣기가 아직 안 그려짐 #183; 정착 창 안
  s5: 보류: 붙여넣기가 아직 안 그려짐 #183; 정착 창 안 #183; receipt 창 안
  s6: 보류(in_flight, Enter 뒤, 쓰기 진행): 우리 붙여넣기가 입력창에 남음 #183; 정착 창 안 #183; receipt 창 안
  s7: 보류(in_flight, 붙여넣기 뒤, 쓰기 진행): 우리 붙여넣기가 입력창에 남음 #183; receipt 창 안
  s8: 보류: 붙여넣기가 아직 안 그려짐 #183; 근거 변화 대기 #183; 정착 창 안 #183; receipt 창 안
  s9: 보류: 붙여넣기가 아직 안 그려짐 #183; 정착 창 안
  s10: 보류(in_flight, Enter 뒤, 쓰기 진행): 우리 붙여넣기가 입력창에 남음 #183; 정착 창 안
  s11: 보류(in_flight, Enter 뒤, 쓰기 진행): 우리 붙여넣기가 입력창에 남음 #183; receipt 창 안
  s12: 보류: 우리 붙여넣기가 입력창에 남음 #183; 정착 창 안 #183; receipt 창 안
  s13: 보류: 붙여넣기가 아직 안 그려짐 #183; 근거 변화 대기 #183; 정착 창 안
  s14: 보류: 붙여넣기가 아직 안 그려짐 #183; 다시 판정 예정 #183; 정착 창 안
  s15: 보류(in_flight, Enter 뒤, 쓰기 진행): 우리 붙여넣기가 입력창에 남음
  s16: 보류: 우리 붙여넣기가 입력창에 남음 #183; 근거 변화 대기 #183; 정착 창 안 #183; receipt 창 안
  s17: 보류: 우리 붙여넣기가 입력창에 남음 #183; 다시 판정 예정 #183; 정착 창 안 #183; receipt 창 안
  s18: 보류: 우리 붙여넣기가 입력창에 남음 #183; 정착 창 안
  s19: 보류: 우리 붙여넣기가 입력창에 남음 #183; receipt 창 안
  s20: 보류: 우리 붙여넣기가 입력창에 남음, 지우기 기록됨 #183; receipt 창 안
  s21: 보류: 우리 붙여넣기가 입력창에 남음 #183; 근거 변화 대기 #183; 정착 창 안
  s22: 보류: 우리 붙여넣기가 입력창에 남음 #183; 다시 판정 예정 #183; 정착 창 안
  s23: 보류: 우리 붙여넣기가 입력창에 남음 #183; 다시 판정 예정 #183; receipt 창 안
  s24: 보류: 우리 붙여넣기가 입력창에 남음
  s25: 보류: 입력창 빔, 지움 키 보냄, 정리 뒤 receipt 창 안 #183; receipt 창 안
  s26: 보류: 우리 붙여넣기가 입력창에 남음, 지우기 기록됨 #183; 다시 판정 예정 #183; receipt 창 안
  s27: 보류: 우리 붙여넣기가 입력창에 남음, 지우기 기록됨
  s28: 보류: 우리 붙여넣기가 입력창에 남음 #183; 다시 판정 예정
  s29: 보류: 입력창 빔, 지움 확인, 정리 뒤 receipt 창 안 #183; receipt 창 안
  s30: 보류: 입력창 빔, 지움 키 보냄, 정리 뒤 receipt 창 안 #183; 다시 판정 예정 #183; receipt 창 안
  s31: 보류: 입력창 빔, 지움 키 보냄, 정리 뒤 receipt 창 안
  s32: 보류: 입력창 빔, 지움 키 보냄, 정리 뒤 receipt 지남 #183; receipt 창 안
  s33: 보류: 우리 붙여넣기가 입력창에 남음, 지우기 기록됨 #183; 다시 판정 예정
  s34: 보류: 입력창 빔, 지움 확인, 정리 뒤 receipt 창 안 #183; 근거 변화 대기 #183; receipt 창 안
  s35: 보류: 입력창 빔, 지움 확인, 정리 뒤 receipt 창 안 #183; 다시 판정 예정 #183; receipt 창 안
  s36: 보류: 입력창 빔, 지움 확인, 정리 뒤 receipt 창 안
  s37: 보류: 입력창 빔, 지움 확인, 정리 뒤 receipt 지남 #183; receipt 창 안
  s38: 보류: 입력창 빔, 지움 키 보냄, 정리 뒤 receipt 창 안 #183; 다시 판정 예정
  s39: 보류: 입력창 빔, 지움 키 보냄, 정리 뒤 receipt 지남 #183; 다시 판정 예정 #183; receipt 창 안
  s40: 보류: 입력창 빔, 지움 키 보냄, 정리 뒤 receipt 지남
  s41: 예약 정산됨, 표지 지우는 중: 입력창 빔, 지움 확인, 정리 뒤 receipt 지남 #183; receipt 창 안
  s42: 보류: 입력창 빔, 지움 확인, 정리 뒤 receipt 창 안 #183; 근거 변화 대기
  s43: 보류: 입력창 빔, 지움 확인, 정리 뒤 receipt 창 안 #183; 다시 판정 예정
  s44: 보류: 입력창 빔, 지움 확인, 정리 뒤 receipt 지남 #183; 다시 판정 예정 #183; receipt 창 안
  s45: 보류: 입력창 빔, 지움 확인, 정리 뒤 receipt 지남
  s46: 보류: 입력창 빔, 지움 키 보냄, 정리 뒤 receipt 지남 #183; 다시 판정 예정
  s47: 보류 해제, 새 입력 대기
  s48: 예약 정산됨, 표지 지우는 중: 입력창 빔, 지움 확인, 정리 뒤 receipt 지남
  s49: 보류: 입력창 빔, 지움 확인, 정리 뒤 receipt 지남 #183; 다시 판정 예정
  s50: 새 입력 턴 시작
  [*] --> s0
  s0 --> s1: 쓰기: 붙여넣기 키
  s1 --> s2: 쓰기: Enter 안 닿음
  s1 --> s3: 붙여넣기가 화면에 그려짐
  s2 --> s4: receipt 대기 시간이 지남
  s2 --> s5: 쓰기 결과 기록(미전달 증거 포함)
  s2 --> s6: 붙여넣기가 화면에 그려짐
  s3 --> s6: 쓰기: Enter 안 닿음
  s3 --> s7: 붙여넣기 정착 시간이 지남
  s4 --> s9: 쓰기 결과 기록(미전달 증거 포함)
  s4 --> s10: 붙여넣기가 화면에 그려짐
  s5 --> s8: 판정 못 함, 보류 유지
  s5 --> s9: receipt 대기 시간이 지남
  s5 --> s12: 붙여넣기가 화면에 그려짐
  s6 --> s10: receipt 대기 시간이 지남
  s6 --> s11: 붙여넣기 정착 시간이 지남
  s6 --> s12: 쓰기 결과 기록(미전달 증거 포함)
  s7 --> s11: 쓰기: Enter 안 닿음
  s8 --> s14: receipt 대기 시간이 지남
  s8 --> s17: 붙여넣기가 화면에 그려짐
  s9 --> s13: 판정 못 함, 보류 유지
  s9 --> s18: 붙여넣기가 화면에 그려짐
  s10 --> s15: 붙여넣기 정착 시간이 지남
  s10 --> s18: 쓰기 결과 기록(미전달 증거 포함)
  s11 --> s15: receipt 대기 시간이 지남
  s11 --> s19: 쓰기 결과 기록(미전달 증거 포함)
  s12 --> s16: 판정 못 함, 보류 유지
  s12 --> s18: receipt 대기 시간이 지남
  s12 --> s19: 붙여넣기 정착 시간이 지남
  s13 --> s22: 붙여넣기가 화면에 그려짐
  s14 --> s13: 판정 못 함, 보류 유지
  s14 --> s22: 붙여넣기가 화면에 그려짐
  s15 --> s24: 쓰기 결과 기록(미전달 증거 포함)
  s16 --> s22: receipt 대기 시간이 지남
  s16 --> s23: 붙여넣기 정착 시간이 지남
  s17 --> s16: 판정 못 함, 보류 유지
  s17 --> s22: receipt 대기 시간이 지남
  s17 --> s23: 붙여넣기 정착 시간이 지남
  s18 --> s21: 판정 못 함, 보류 유지
  s18 --> s24: 붙여넣기 정착 시간이 지남
  s19 --> s20: 우리 글 정확 일치, 지우기 기록
  s19 --> s24: receipt 대기 시간이 지남
  s20 --> s25: 게이트로 지움 키를 보냄
  s20 --> s27: receipt 대기 시간이 지남
  s21 --> s28: 붙여넣기 정착 시간이 지남
  s22 --> s21: 판정 못 함, 보류 유지
  s22 --> s28: 붙여넣기 정착 시간이 지남
  s23 --> s26: 우리 글 정확 일치, 지우기 기록
  s23 --> s28: receipt 대기 시간이 지남
  s24 --> s27: 우리 글 정확 일치, 지우기 기록
  s25 --> s29: 지움 확인 기록
  s25 --> s31: receipt 대기 시간이 지남
  s25 --> s32: 정리 뒤 receipt 시간이 지남
  s26 --> s30: 게이트로 지움 키를 보냄
  s26 --> s33: receipt 대기 시간이 지남
  s27 --> s31: 게이트로 지움 키를 보냄
  s28 --> s33: 우리 글 정확 일치, 지우기 기록
  s29 --> s34: 빈 입력창, 정리 뒤 receipt 대기
  s29 --> s36: receipt 대기 시간이 지남
  s29 --> s37: 정리 뒤 receipt 시간이 지남
  s30 --> s35: 지움 확인 기록
  s30 --> s38: receipt 대기 시간이 지남
  s30 --> s39: 정리 뒤 receipt 시간이 지남
  s31 --> s36: 지움 확인 기록
  s31 --> s40: 정리 뒤 receipt 시간이 지남
  s32 --> s37: 지움 확인 기록
  s32 --> s40: receipt 대기 시간이 지남
  s33 --> s38: 게이트로 지움 키를 보냄
  s34 --> s43: receipt 대기 시간이 지남
  s34 --> s44: 정리 뒤 receipt 시간이 지남
  s35 --> s34: 빈 입력창, 정리 뒤 receipt 대기
  s35 --> s43: receipt 대기 시간이 지남
  s35 --> s44: 정리 뒤 receipt 시간이 지남
  s36 --> s42: 빈 입력창, 정리 뒤 receipt 대기
  s36 --> s45: 정리 뒤 receipt 시간이 지남
  s37 --> s41: 미전달 증명, 예약 정산
  s37 --> s45: receipt 대기 시간이 지남
  s38 --> s43: 지움 확인 기록
  s38 --> s46: 정리 뒤 receipt 시간이 지남
  s39 --> s44: 지움 확인 기록
  s39 --> s46: receipt 대기 시간이 지남
  s40 --> s45: 지움 확인 기록
  s41 --> s47: 표지를 지움
  s41 --> s48: receipt 대기 시간이 지남
  s42 --> s49: 정리 뒤 receipt 시간이 지남
  s43 --> s42: 빈 입력창, 정리 뒤 receipt 대기
  s43 --> s49: 정리 뒤 receipt 시간이 지남
  s44 --> s41: 미전달 증명, 예약 정산
  s44 --> s49: receipt 대기 시간이 지남
  s45 --> s48: 미전달 증명, 예약 정산
  s46 --> s49: 지움 확인 기록
  s47 --> s50: 새 입력 붙여넣기와 Enter
  s48 --> s47: 표지를 지움
  s49 --> s48: 미전달 증명, 예약 정산
  class s0 yellow
  class s1 yellow
  class s2 yellow
  class s3 yellow
  class s4 yellow
  class s5 yellow
  class s6 yellow
  class s7 yellow
  class s8 yellow
  class s9 yellow
  class s10 yellow
  class s11 yellow
  class s12 yellow
  class s13 yellow
  class s14 yellow
  class s15 yellow
  class s16 yellow
  class s17 yellow
  class s18 yellow
  class s19 yellow
  class s20 yellow
  class s21 yellow
  class s22 yellow
  class s23 yellow
  class s24 yellow
  class s25 yellow
  class s26 yellow
  class s27 yellow
  class s28 yellow
  class s29 yellow
  class s30 yellow
  class s31 yellow
  class s32 yellow
  class s33 yellow
  class s34 yellow
  class s35 yellow
  class s36 yellow
  class s37 yellow
  class s38 yellow
  class s39 yellow
  class s40 yellow
  class s41 yellow
  class s42 yellow
  class s43 yellow
  class s44 yellow
  class s45 yellow
  class s46 yellow
  class s47 teal
  class s48 yellow
  class s49 yellow
  class s50 teal
```

- [수정 전 차트](herdr-input-hold.before.chart.mmd): 시작 거절 2회 뒤 retained, 표지 영구.
- [결과 기록 전 재시작](herdr-input-hold.restart-in-flight.chart.mmd): `in_flight`로 남은 표지. 원문이 남았으면 정리해서 "미전달"로, 빈 입력창이면 알림 row를 확보한 뒤 "전달 미확인"으로 풀리고 다음 입력이 시작된다.
- [in_flight 영구 보류 대조군](herdr-input-hold.in-flight-keep.chart.mmd): 개정 4 동작. 빈 입력창인데 알림 뒤 영구 보류.
- [예약 미정산 대조군](herdr-input-hold.no-settle-reservation.chart.mmd): 표지를 지워도 "보류 해제, readiness 예약 남음"에서 멈춘다.

## 주요 반례

- `MutInFlightKeep`(개정 5): 키 전 재시작 → 빈 입력창, 증거 없음 → 판정 실패 2회 → 알림 → 근거 변화 대기에서 영구(HoldEventuallyReleased·LaterInputStarts RED). 설계는 같은 경로에서 알림 row 확보 뒤 해제한다.
- `MutNoWriteLock`(개정 5): 판정이 쓰기 잠금을 기다리지 않으면 쓰기가 살아 있는지 몰라 창을 표지 기록 시각부터 잰다. 붙여넣기 키 직후(아직 안 그려짐) 빈 입력창으로 보고 알림 → 전달 미확인 해제 → 새 입력이 남은 글 위에 붙고 → 원 입력의 Enter가 나중에 닿는다(OriginalNotOvertaken·NoPasteOverResidue·NoReleaseOnResidue RED).
- `MutLateTranscriptAfterClearReceipt`(개정 5, 리뷰 P2-1 권고): 지우기 기록 → 사람이 우리 글에 Enter → 정리 뒤 receipt 창이 transcript보다 먼저 끝남 → 보존된 증거로 "미전달" 판정(UndeliveredIsTrue RED). 설계는 정리 단계 빈 입력창 중 우리 키로 비운 것이 확인되지 않은 경우를 "전달 미확인"으로 해제하고 알림을 보낸다.
- `MutInFlightAsRefused`: Enter가 pane에 닿음 → 결과 기록 전 재시작 → `in_flight`를 `enter_refused`처럼 읽어 미전달 판정(UndeliveredIsTrue RED).
- `MutSightingGate`: 우리 본문이 보이지만 규칙 3이 막아 판정 실패 → 알림 뒤 영구 보류(ReadableOursCleaned·HoldEventuallyReleased RED).
- `MutNonceKey`: 첫 보류 알림(키 E) → 해제 → 두 번째 보류(판독 불가) → 같은 키 E라 이 보류의 알림 0(HoldReleasedOrNoticed RED).
- `MutFreshBasis`(S1 수리): 판독 불가 판정 → 알림 enqueue 중(감시 등록 전) 부하가 끝나 판독 회복 → 감시가 등록 시점의 새 화면을 기준으로 잡아 변화 없음 → "근거 변화 대기"에서 영구(HoldEventuallyReleased·HoldReleasedOrNoticed·LaterInputStarts·ReadableOursCleaned RED). 같은 경로에서 판정이 쓴 근거를 감시 기준으로 넘기면(`LoadSpike`) 다시 판정해 해제한다.
- `MutStopOnIntent`: 판독 불가 → 알림 의도 기록 → enqueue 실패 → 재시도를 멈춤 → 알림 0으로 영구.

## 결과 (기대 집합 = 실제 집합, 41 cfg)

| cfg | 시나리오 | 기대 위반 | 실제 위반 | 상태 수 |
|---|---|---|---|---|
| `HerdrInputHoldBefore` | main: 사건 재현 | HoldEventuallyReleased, HoldReleasedOrNoticed, LaterInputStarts, ReadableOursCleaned | HoldEventuallyReleased, HoldReleasedOrNoticed, LaterInputStarts, ReadableOursCleaned | 28 |
| `HerdrInputHoldBeforeEnds` | main + 실행 종료(C5~C10) | LaterInputStarts | LaterInputStarts | 56 |
| `HerdrInputHoldEnqueueFail` | 설계: 판독 불가 + 첫 enqueue 실패(예상) | HoldEventuallyReleased, LaterInputStarts | HoldEventuallyReleased, LaterInputStarts | 169 |
| `HerdrInputHoldEnterSendFail` | 설계: Enter 송신 실패(transcript 늦으면 전달 미확인 해제) | 없음 | 없음 | 307 |
| `HerdrInputHoldFixed` | 설계: 사건 재현(enterRefused, Cancelled{1} 포함), in_flight → 결과 기록 | 없음 | 없음 | 73 |
| `HerdrInputHoldLegacy` | 설계: v1 표지 + 남은 글(예상) | HoldEventuallyReleased, LaterInputStarts | HoldEventuallyReleased, LaterInputStarts | 49 |
| `HerdrInputHoldLoadSpike` | 설계: 첫 판독 실패 뒤 회복 | 없음 | 없음 | 608 |
| `HerdrInputHoldMutEmptyOnlyWake` | 대조: 빈 입력창일 때만 깨움 | HoldEventuallyReleased, HoldReleasedOrNoticed, LaterInputStarts, ReadableOursCleaned | HoldEventuallyReleased, HoldReleasedOrNoticed, LaterInputStarts, ReadableOursCleaned | 624 |
| `HerdrInputHoldMutFreshBasis` | 대조(S1 수리): 판정이 쓴 근거 대신 감시 등록 시점의 새 화면을 감시 기준으로(판독 불가 뒤 회복, 알림 enqueue 중 화면 변화) | HoldEventuallyReleased, HoldReleasedOrNoticed, LaterInputStarts, ReadableOursCleaned | HoldEventuallyReleased, HoldReleasedOrNoticed, LaterInputStarts, ReadableOursCleaned | 638 |
| `HerdrInputHoldMutInFlightAsRefused` | 대조: 결과 미기록(in_flight)을 enter_refused로 취급(+in_flight 재시작) | UndeliveredIsTrue | UndeliveredIsTrue | 140 |
| `HerdrInputHoldMutHeldOnlyNotice` | 대조(S1): 보류 알림 문구에 미확인·재전송 안내 없음(판독 불가로 먼저 알림 → 빈 입력창 미확인 해제, +in_flight 재시작) | UnconfirmedNoticeGuides | UnconfirmedNoticeGuides | 1138 |
| `HerdrInputHoldMutInFlightKeep` | 대조(개정 5): 규칙 7에서 보류 유지(개정 4 동작, +in_flight 재시작) | HoldEventuallyReleased, LaterInputStarts | HoldEventuallyReleased, LaterInputStarts | 321 |
| `HerdrInputHoldMutLateTranscriptAfterClearReceipt` | 대조(개정 5): 정리 단계 빈 입력창을 미전달로(사람 Enter + 늦은 transcript) | UndeliveredIsTrue | UndeliveredIsTrue | 56 |
| `HerdrInputHoldMutNoSelfRetry` | 대조: 자체 재시도 없음 | HoldEventuallyReleased, HoldReleasedOrNoticed, LaterInputStarts | HoldEventuallyReleased, HoldReleasedOrNoticed, LaterInputStarts | 74 |
| `HerdrInputHoldMutNoSettleReservation` | 대조: 예약 미정산 해제 | LaterInputStarts | LaterInputStarts | 69 |
| `HerdrInputHoldMutNoWriteLock` | 대조(개정 5): 판정이 쓰기 잠금을 기다리지 않음(+Enter 송신 실패) | LaterInputStarts, NoPasteOverResidue, NoReleaseOnResidue, OriginalNotOvertaken | LaterInputStarts, NoPasteOverResidue, NoReleaseOnResidue, OriginalNotOvertaken | 780 |
| `HerdrInputHoldMutNonceKey` | 대조: 실행 nonce 단위 알림 dedupe | HoldReleasedOrNoticed | HoldReleasedOrNoticed | 628 |
| `HerdrInputHoldMutOpaqueFailure` | 대조: 보류를 start failure로 | LaterInputStarts | LaterInputStarts | 765 |
| `HerdrInputHoldMutReleaseOnResidue` | 대조: 우리 글을 안 지우고 해제 | LaterInputStarts, NoReleaseOnResidue | LaterInputStarts, NoReleaseOnResidue | 23 |
| `HerdrInputHoldMutReleaseOnUnread` | 대조: 판독 불가를 빈 것으로 | LaterInputStarts, NoReleaseOnResidue | LaterInputStarts, NoReleaseOnResidue | 73 |
| `HerdrInputHoldMutResendNoSettle` | 대조: 창 없이 미전달 판정 + 재전달 | LaterInputStarts, NoPasteOverResidue, NoReleaseOnResidue, OriginalAtMostOnce, UndeliveredIsTrue | LaterInputStarts, NoPasteOverResidue, NoReleaseOnResidue, OriginalAtMostOnce, UndeliveredIsTrue | 25 |
| `HerdrInputHoldMutShapeDelete` | 대조: 모양·접두어·접은 공백으로 삭제 | NoHumanTextDeleted | NoHumanTextDeleted | 51 |
| `HerdrInputHoldMutSightingGate` | 대조: 규칙 3이 우리 본문까지 차단 | HoldEventuallyReleased, LaterInputStarts, ReadableOursCleaned | HoldEventuallyReleased, LaterInputStarts, ReadableOursCleaned | 85 |
| `HerdrInputHoldMutSkipPasteSettle` | 대조: enterRefused가 정착 창 생략 | LaterInputStarts, NoPasteOverResidue, NoReleaseOnResidue | LaterInputStarts, NoPasteOverResidue, NoReleaseOnResidue | 20 |
| `HerdrInputHoldMutStopOnIntent` | 대조: 알림 의도만 보고 재시도 중단(+enqueue 실패) | HoldEventuallyReleased, HoldReleasedOrNoticed, LaterInputStarts | HoldEventuallyReleased, HoldReleasedOrNoticed, LaterInputStarts | 123 |
| `HerdrInputHoldMutTimeReceipt` | 대조: 시각 이후 user를 전달 증거로 | DeliveredIsTrue, LaterInputStarts, NoReleaseOnResidue | DeliveredIsTrue, LaterInputStarts, NoReleaseOnResidue | 72 |
| `HerdrInputHoldPasteSendFail` | 설계: 붙여넣기 송신 실패 | 없음 | 없음 | 105 |
| `HerdrInputHoldPersonEdits` | 설계: 사람이 우리 글을 고친 뒤 보냄(덧붙임·공백 포함) | 없음 | 없음 | 343 |
| `HerdrInputHoldPersonLeaves` | 설계: 사람 초안이 결국 비워짐 | 없음 | 없음 | 580 |
| `HerdrInputHoldPersonStays` | 설계: 사람 초안이 계속 남음(예상) | HoldEventuallyReleased, LaterInputStarts | HoldEventuallyReleased, LaterInputStarts | 278 |
| `HerdrInputHoldPersonSubmits` | 설계: 지우기 기록 뒤 키 전에 사람이 우리 글에 Enter(transcript가 창보다 늦을 수 있음) | 없음 | 없음 | 329 |
| `HerdrInputHoldPreNoticedInFlight` | 설계(S1): 판독 불가로 보류 알림이 먼저 나간 뒤 빈 입력창 미확인 해제(+in_flight 재시작). 같은 cfg를 main 정책으로 돌리면 HoldEventuallyReleased·HoldReleasedOrNoticed·ReadableOursCleaned·LaterInputStarts RED | 없음 | 없음 | 1669 |
| `HerdrInputHoldRestart` | 설계 + 결과 기록 뒤 재시작 1회(지우기 기록·키·확인·정산·삭제 사이 어디서나) | 없음 | 없음 | 329 |
| `HerdrInputHoldRestartInFlight` | 설계: 결과 기록 전 재시작(키 전·붙여넣기 뒤·Enter 뒤) | 없음 | 없음 | 323 |
| `HerdrInputHoldRestartInFlightPaste` | 설계: pasteSendFail + 결과 기록 전 재시작 | 없음 | 없음 | 417 |
| `HerdrInputHoldRestartInFlightSend` | 설계: enterSendFail + 결과 기록 전 재시작(Enter가 실제로 간 경우 포함) | 없음 | 없음 | 748 |
| `HerdrInputHoldRestartInFlightTwice` | 설계: enterSendFail + 결과 기록 전 재시작 + 어디서나 두 번째 재시작(알림·해제 사이 포함) | 없음 | 없음 | 2085 |
| `HerdrInputHoldRestartUnreadable` | 설계: 판독 불가 + 재시작(알림 의도·enqueue·확보 사이 포함, 예상) | HoldEventuallyReleased, LaterInputStarts | HoldEventuallyReleased, LaterInputStarts | 558 |
| `HerdrInputHoldSecondHold` | 설계: 같은 실행에서 두 번째 보류(판독 불가) | 없음 | 없음 | 630 |
| `HerdrInputHoldStashOther` | 설계: C-s → 다른 입력 B → stash 복귀 | 없음 | 없음 | 554 |
| `HerdrInputHoldUnreadable` | 설계: 판독 계속 불가(예상) | HoldEventuallyReleased, LaterInputStarts | HoldEventuallyReleased, LaterInputStarts | 101 |

- 예상 위반(PersonStays·Unreadable·RestartUnreadable·EnqueueFail·Legacy): 남은 글이 사람 것이거나, 판독할 수 없거나, v1 표지라 증명할 수 없으면 보류를 유지한다. 보류 단위 `HoldReleasedOrNoticed`와 `NoticeAtMostOnce`는 통과한다. 이 경우는 이슈 DoD의 "입력창에 글이 남은 경우"이거나 입력창을 읽을 수 없는 경우다.
- `RestartInFlight*` 네 cfg는 개정 5에서 GREEN이다. `RestartInFlightSend`·`RestartInFlightTwice`는 Enter가 실제로 pane에 닿은 뒤 결과 기록 전에 재시작한 경로를 포함한다. 거기서도 `OriginalAtMostOnce`(같은 입력 2회 제출 0)와 `OriginalNotOvertaken`(다음 입력이 원 입력을 앞지르지 않음)이 통과한다. `RestartInFlightTwice`는 알림 의도·enqueue·확보 기록·정산·삭제 사이의 두 번째 재시작을 포함하며, `NoticeAtMostOnce`·`UnconfirmedNoticed`가 통과한다.
- 개정 5에서 뺀 대조군:
  - `MutIgnoreTranscript`, `MutOverwriteProof`: 규칙 7 해제가 두 결함을 흡수한다. transcript를 무시하거나 증거를 덮어써도 빈 입력창은 알림과 "전달 미확인" 해제로 끝나므로 어떤 규칙도 깨지지 않는다. 남는 비용은 불필요한 알림 1회와 덜 정확한 표시다. 증거를 따로 보존하는 계약(P1-B)은 설계에 그대로 남는다(설계 5장).
  - `MutSkipClearReceipt`: `MutLateTranscriptAfterClearReceipt`로 바꿨다.
- `PreNoticedInFlight` GREEN(S1, 리뷰 5 P1-1): 판독 불가 2회로 보류 알림 row가 먼저 생기고, 판독이 회복된 뒤 빈 입력창에서 미확인 해제한다. 해제는 기존 row를 다시 쓰지 않으므로 그 row의 문구가 처음부터 미확인·재전송 안내를 담아야 `UnconfirmedNoticeGuides`가 통과한다. 이유별 문구로 되돌린 `MutHeldOnlyNotice`는 이 규칙만 깬다.
- `SecondHold` GREEN: 두 보류 각각이 해제되거나 자기 알림을 받는다.
- `BeforeEnds`: main에서도 실행이 끝나면 표지는 풀린다.

## #8536 S1b 재부팅 뒤 전달 정산

수정 전 코드 SHA는 `8f50b06144e202db7fade1df166b9819059748ed`다. 결과를 기록하기 전에 Enter가 전달된 경로를 기존 `HerdrInputHoldRestartInFlightSend`에 확장했다. `Boot`에서 같은 경로로 읽은 transcript의 장치·inode와 시각 증거를 관측한다. `earlierBoot`는 장치가 다르고 inode가 같으며 `recorded_at`이 이번 부팅보다 앞서는 경우다. `DeliveredSeen`은 원래 파일과 `earlierBoot` 모두에서 저장 오프셋 이후 사용자 프레임의 해시 일치를 요구한다. `Choices`는 실행의 busy 관문을 지난 다음 이 증거로 `Delivered`를 선택한다. 파일 신원 관문은 [hold_resolve.rs:368](../../../src/services/claude/herdr_turn/hold_resolve.rs#L368), 공유 판정은 [renumber.rs:21](../../../src/services/claude_tui/source_verify/renumber.rs#L21)에서 확인할 수 있다.

### 정산 진입점 전수표

| 진입점 | 모델 전이 | 수정 전 장치 변경 | 수정 후 장치 변경 |
|---|---|---|---|
| 첫 입력 재판정 [first_input.rs:302](../../../src/services/claude/herdr_turn/first_input.rs#L302) | `Resolve` → `Choices` | `judge`가 저장 장치와 달라 전달 증거를 놓친다. 빈 입력창에서 대기 창이 지나면 공지를 확보해 `Unconfirmed`로 해제한다. | 실행 확인과 busy 관문을 거친 뒤 이전 부팅의 동일 inode와 정확한 프레임으로 `Delivered`를 정산한다. |
| 보류 감시 [first_input.rs:365](../../../src/services/claude/herdr_turn/first_input.rs#L365) | `Arm` → `Wake` → `Resolve` | 감시가 깨우면 첫 입력 경로가 다시 판정하지만 장치 변경에서 전달 증거를 놓친다. | 화면·길이·대기 창 변화 또는 공지 재시도가 깨운 뒤 같은 `judge`가 전달 증거를 읽는다. |
| Busy 입력의 수신 확인 뒤 정산 [busy/herdr.rs:188](../../../src/services/claude_tui/host_input/busy/herdr.rs#L188) | `BusyInject` 이후 공통 `Resolve` 판정 | `after_busy`의 한 번 판정에서 전달 증거를 놓친다. 이 경로에는 공지 포트가 없어 공지가 필요한 경우 보류가 남는다. | `after_busy`가 같은 composer 잠금에서 `resolve` → `judge`를 호출한다. 충분한 증거가 있고 입력창이 busy 상태를 벗어났으면 공지 없이 정산한다. |

### TLC 결과

동일한 재부팅 시나리오에서 기존 장치·inode 완전 일치 규칙과 수정된 규칙을 비교했다. `RebootReceiptRecognized`와 `HoldEventuallyReleased`를 함께 확인해, 충분한 증거가 있는 보류가 지움 키나 공지 의도 없이 `Delivered`로 해제되는지 검증했다.

| `HerdrInputHoldRestartInFlightSend` | `RebootReceiptRecognized` | `DeliveredIsTrue` | `OriginalAtMostOnce` | TLC 상태 수 |
|---|---|---|---|---|
| 수정 전 규칙 | FAIL | PASS | PASS | 반례 발견 시 735개 |
| 수정 후 규칙 | PASS | PASS | PASS | 전체 1,560개 |

수정 전 반례에서 Enter가 전달되고 transcript에 기록된 뒤 결과 기록 전에 프로세스가 중단된다. 부팅 뒤 `earlierBoot`에서 정확한 프레임을 찾을 수 있어도 `Resolve`가 미확인 공지 의도를 기록한다. 수정 후 `DeliveredIsTrue`는 동일 부팅에서 장치 변경, 다른 inode, 알 수 없는 시각, 프레임 불일치에서 `Delivered`가 나오지 않는 것도 확인한다. TLC 2.19에서 `Fixed`와 `RestartInFlight`, `RestartInFlightPaste`, `RestartInFlightSend`, `RestartInFlightTwice`의 기대 위반과 실제 위반은 모두 0건이었다.

시험 범주 ② 전달 불변식. [기존 Rust 표 시험](../../../src/services/claude/herdr_turn/hold_resolve_tests.rs#L106)에 네 행을 추가했다. 전달 증거가 일치하는 행은 `Clear(Some(Delivered))`와 키·공지 0회를, 나머지 세 행은 기존 미확인 정산을 단언한다. 늘어난 시험 코드는 장치·inode·프레임 조건을 각각 재현하고 부수 효과를 확인하기 위한 것이다.

시험 범주 ⑥ TLC. 기존 `HerdrInputHoldRestartInFlightSend` 설정에 이전 부팅의 전달 증거를 추가했다.

## Transcript 기반 보류 정산

`transcript` 정책은 기록된 오프셋 뒤의 정확한 프레임으로 전달을 정산한다. 15초 receipt 창이 지나도 전달 증거가 없으면 원문 보관 안내 행을 먼저 확보한다. 시간 초과 뒤에도 transcript에 기록이 도착할 수 있다.

만료 정리는 같은 패스에서 입력창의 무손실 본문을 읽어 원래 프레임이나 기록된 접두부와 대조한다([claude/herdr_turn/hold_resolve.rs:231](../../../src/services/claude/herdr_turn/hold_resolve.rs#L231)). 입력창 본문과 스크롤백의 `current work`는 busy 증거에서 제외한다. 실제 interrupt footer([claude_tui/busy_inject/screen.rs:240](../../../src/services/claude_tui/busy_inject/screen.rs#L240))나 모달이 보일 때, 캡처가 없거나 본문을 읽을 수 없을 때는 지움 키 없이 만료 보류를 해제한다. 입력 제출 경로는 별도로 준비 증거와 모달·초안을 확인한다.

본문은 바로 앞 캡처와 대조해 최대 32개 Backspace씩 지우되 완전한 헤더를 남긴다. 헤더만 남으면 한 묶음으로 지운다. 32자를 넘는 헤더 한 줄에는 Ctrl-U 한 키를 쓴다. 묶음 뒤에 완전한 `[User: …]` 헤더가 남을 때만 키 전송 전에 접두부의 해시(끝 공백 제외)와 글자 수를 저장한다([claude/herdr_turn/hold_resolve.rs:280](../../../src/services/claude/herdr_turn/hold_resolve.rs#L280)). 전송 전 거절이 확인되면 해당 묶음이 추가한 접두부를 제거한다([claude/herdr_turn/hold_resolve.rs:286](../../../src/services/claude/herdr_turn/hold_resolve.rs#L286)). 전송 여부가 불확실하면 기록을 유지한다([claude/herdr_turn/hold_resolve.rs:294](../../../src/services/claude/herdr_turn/hold_resolve.rs#L294)). 디스크에서 읽은 이전 기록의 헤더가 잘린 접두부도 재시작 뒤 지울 근거에서 제외한다([claude/herdr_turn/hold_resolve.rs:221](../../../src/services/claude/herdr_turn/hold_resolve.rs#L221)). 키가 거절되거나 응답이 유실되거나 키 뒤에도 우리 프레임이 보이면 30초 후 다시 판정한다. 캡처가 실패하거나 모달, busy footer, 빈 상자, 다른 본문을 보면 추가 키를 보내지 않고 해제한다.

묶음 직전 캡처와 키 적용 사이에 사람이 같은 상자에 타자하면 Backspace가 방금 타자한 글을 지울 수 있다. 비교와 지움의 원자성은 가정 A15에 남는다. 이전 버전에서 남긴 짧은 조각은 사람의 입력과 구별할 수 없으므로 지우지 않는다.

`ReceiptChoices`는 새 시나리오에서 키를 보내기 전 준비, 프레임 접두부 기록, 키 적용, 재시작 후 판정을 나눈다. 다른 기존 시나리오에서는 지움 묶음을 합쳐 모델링한다. 전송 전 거절과 응답 유실은 Rust 표 시험이 다룬다.

`Unreadable`, `RestartUnreadable`, `EnqueueFail`에서 `ReceiptExpiryNoticed`, `HoldEventuallyReleased`, `LaterInputStarts`가 통과한다. 남는 위반은 `NoPasteOverResidue` 하나다. 입력창을 끝내 읽을 수 없으면 남은 우리 글을 볼 수 없으므로 다음 입력이 그 위에 붙을 수 있다. 영구 보류 대신 이 비용을 택했다(12-08 결정: 입력 경로에서 화면 판독 실패는 보류 사유가 아니다). 섞인 제출은 transcript 수신 확인에서 프레임 불일치로 드러난다.

### 화면 판독 진입점 전수표

화면을 읽을 수 없으면 그 자체로 Herdr 만료 보류나 tmux 제출 모달 감시를 유지하지 않는다. 실제로 읽힌 초안·모달, tmux copy mode, transcript 준비 증거, 지움 키의 전송 결과는 각각 아래 경계에서 처리한다.

화면→보류 분기의 분류:

- **0개**: 만료 해제(`hold_resolve.rs` `resolve`·`own_frame_gone`). receipt 만료와 보관 안내 확보 뒤에는 화면이나 지움 키 결과와 상관없이 `Undelivered`로 해제한다.
- **승인 예외(붙여넣기 전 모달·초안 보호)**: 12-09 사용자 모달 보호 유지 결정과 이슈 결정(붙여넣기 전 모달·stash 초안 판독, 판독 실패는 진행)에 따른다. 모달 판독은 붙여넣기 직전 1회와 보류 감시뿐이고, 대기 중에는 화면을 읽지 않는다. 위치는 모두 아래와 같고 어느 것도 판독 실패로 보류하지 않는다.
  - `when_idle` 준비 증명 뒤·예약 직전 판독(붙여넣기 판정에 그대로 쓴다) [services/claude/herdr_turn/composer.rs:205](../../../src/services/claude/herdr_turn/composer.rs#L205): 모달 `Waits(Modal)`, `Person`·`AgentDesk` 본문 `Unknown`.
  - 보류 감시 `held_input_screen` [services/claude/herdr_turn/first_input.rs:731](../../../src/services/claude/herdr_turn/first_input.rs#L731): 위와 같은 판정으로 `Ready`/`Unknown`. 그 전에 앞 보류가 남긴 자기 프레임을 지운다([services/claude/herdr_turn/first_input.rs:710](../../../src/services/claude/herdr_turn/first_input.rs#L710)).
  - 자기 쓰기 승인 `composer_lock.rs` `composer_admission`, tmux 초안 보류 `draft_hold.rs`.
  - `Waits(Modal)`은 [services/claude/herdr_turn/first_input.rs:405](../../../src/services/claude/herdr_turn/first_input.rs#L405)에서 준비 보류가 되고, 감시가 모달이 사라진 캡처에서 깨운다.
- **기존 코드(이 조각이 넓히지 않음, 후속 범위)**: (대기 창 끝 busy 화면 `Waits(Screen)`·`own_turn` busy 화면은 #8081에서 Herdr 첫 입력에서 뺐다 — 아래 절) legacy Herdr busy 주입 `judge`(origin/main `src/services/discord/health/turn_deliver/inject/herdr.rs:159`). 이 조각은 `watched.rs`의 캡처 실패를 진행으로 좁혔을 뿐 분기를 늘리지 않았다. 남은 정리는 후속 #8818·#8691-s2 범위다.

| 영역 | 진입점 | 화면 판독 결과 | 처리 | 남긴/바꾼 이유와 탈출 조건 |
|---|---|---|---|---|
| `hold_resolve` 만료 정리 | [claude/herdr_turn/hold_resolve.rs:159](../../../src/services/claude/herdr_turn/hold_resolve.rs#L159) → [claude/herdr_turn/hold_resolve.rs:231](../../../src/services/claude/herdr_turn/hold_resolve.rs#L231), 판독 [claude/herdr_turn/hold_resolve.rs:252](../../../src/services/claude/herdr_turn/hold_resolve.rs#L252) | 모달·실제 interrupt footer / 원래 프레임·프레임 접두부 / 판독 실패·빈 상자·다른 본문 | 키 없이 해제 / 묶음별 정리 / 키 없이 해제 | 프레임 접두부만 전송 전에 기록([claude/herdr_turn/hold_resolve.rs:280](../../../src/services/claude/herdr_turn/hold_resolve.rs#L280)). 정리 키는 최선만 다한다: 키 거절·응답 유실·늦게 그려진 잔류 본문이 보여도 경고 1회 뒤 `Undelivered`로 해제한다. 남은 프레임의 정리 근거는 보류와 따로 `herdr_input_leftovers`에 남아, 다음 입력의 첫 키 전([services/claude/herdr_turn/first_input.rs:315](../../../src/services/claude/herdr_turn/first_input.rs#L315))과 보류 감시가 `clear_leftover`로 지운다(시험 `a_frame_left_at_release_is_cleared_before_the_next_input_submits_once`). **화면→`Kept` 분기 0개**(시험 `claude_hold_expiry_clears_only_its_own_frame_batch_by_batch`의 partial·refused·lost·unapplied·drawn-late 사례). |
| `hold_resolve` 판정 | [claude/herdr_turn/hold_resolve.rs:116](../../../src/services/claude/herdr_turn/hold_resolve.rs#L116), [claude/herdr_turn/hold_resolve.rs:358](../../../src/services/claude/herdr_turn/hold_resolve.rs#L358), [claude/herdr_turn/hold_resolve.rs:440](../../../src/services/claude/herdr_turn/hold_resolve.rs#L440) | 읽지 않음 | transcript의 전달 증거, receipt 만료, 보관 안내를 판정한다 | 감시는 transcript·만료 시각·30초 재시도만 본다. |
| 첫 입력 `when_idle` | 정착된 stop 정리 [services/claude/herdr_turn/composer.rs:147](../../../src/services/claude/herdr_turn/composer.rs#L147) → `clear_if_sent` [services/claude/herdr_stop_restored.rs:37](../../../src/services/claude/herdr_stop_restored.rs#L37), 예약 뒤 판정 [services/claude/herdr_turn/composer.rs:205](../../../src/services/claude/herdr_turn/composer.rs#L205) | 정착된 stop 뒤 입력창 상자 없음·판독 불가(대화상자 없음) / 대화상자·모달 / `Person`·`AgentDesk` / `Unread`·`None`·빈 입력창 | 판정 없이 진행 / `Modal` 보류 / `Unknown` 보류 / 진행 | 남김: 보이는 글과 모달만 보류. 정리는 그 stop의 입력과 정확히 같은 글만 지운다. 탈출: 아래 감시가 글·모달이 사라진 캡처에서 깨운다. |
| 첫 입력 보류 감시 | [services/claude/herdr_turn/first_input.rs:390](../../../src/services/claude/herdr_turn/first_input.rs#L390) → `held_input_screen` [services/claude/herdr_turn/first_input.rs:697](../../../src/services/claude/herdr_turn/first_input.rs#L697), 정착된 stop 정리 [services/claude/herdr_turn/first_input.rs:710](../../../src/services/claude/herdr_turn/first_input.rs#L710), 판정 [services/claude/herdr_turn/first_input.rs:731](../../../src/services/claude/herdr_turn/first_input.rs#L731) | transcript 준비 없음 / 위 `when_idle`과 같은 판정 | `Unknown`(화면 읽지 않음, [services/claude/herdr_turn/first_input.rs:728](../../../src/services/claude/herdr_turn/first_input.rs#L728)) / 같은 판정으로 `Ready`/`Unknown` | 남김: 제출 경로와 같은 계약이어야 감시가 헛깨우지 않는다. 판독 실패는 `Ready`다. |
| 대기 창 종료 판정 | [services/claude_tui/readiness/watched.rs:265](../../../src/services/claude_tui/readiness/watched.rs#L265) | Herdr 첫 입력(`settling_lost_source`): 읽지 않음 / tmux 준비(`wait.rs`)만: `None`·빈 캡처·busy 표시 없음 / busy footer가 보임 | Herdr: `Expiry::Unproven(Refused)` / tmux: `Unproven(Refused)` / `Waits(WaitCause::Screen)` | 바꿈(#8081): Herdr는 훅·transcript·예약만으로 정산한다. 좁은 pane에서 줄바꿈된 옛 busy footer가 보류를 만들던 분기를 뺐다(시험 `a_timed_out_hold_tells_an_unmoved_idle_source_from_a_running_turn`). |
| 대기 창 끝 `OwnTurn` | [services/claude/herdr_turn/composer.rs:190](../../../src/services/claude/herdr_turn/composer.rs#L190) | 읽지 않음 | 보류 키 전이 아닐 때 `Unproven::Refused`만 `WaitCause::OwnTurn` 보류 / `Retained`·`Lost`·보류 키 전 `Refused`는 `Unproven`으로 기존 미전송 정산 | 바꿈(#8081): `own_turn`의 `Retained` busy 화면 판독을 뺐다. 끝난 같은 실행의 옛 footer는 우리 턴 증거가 아니다(시험 `a_herdr_unproven_refusal_is_a_timed_hold_not_its_own_turn`의 `QuietBusy`). |
| 대기 창 끝 `Screen` | 삭제(#8081): `first_input.rs`의 `Waits(Screen)`→`HERDR_SCREEN_UNPROVEN` 연결과 그 상수·`effect.rs` 분기 | — | Herdr에서 `Screen` 원인이 생기지 않는다 | 기한 정산은 `Unproven` → 보류 키 전 `ReadinessHeld`(기존 `effect.rs` `run`의 미전송 정산)로 간다. |
| 입력창 본문·stash 판정 | [claude_tui/busy_inject/ownership.rs:79](../../../src/services/claude_tui/busy_inject/ownership.rs#L79), [claude_tui/busy_inject/screen.rs:209](../../../src/services/claude_tui/busy_inject/screen.rs#L209), [claude_tui/busy_inject/screen.rs:220](../../../src/services/claude_tui/busy_inject/screen.rs#L220), [claude_tui/busy_inject/screen.rs:114](../../../src/services/claude_tui/busy_inject/screen.rs#L114) | 완전한 본문과 일반 footer / 인접 stash 표지 / 측정하지 않은 effort 행 | 본문 판독 / 사람 글을 보호하고 프레임 정리 생략 / stash는 미확정, C-s 생략 | 상자와 footer가 본문을 증명하면 effort 상태줄에서도 해시를 대조할 수 있다. 스크롤백에 인용된 표지는 stash 근거에서 제외한다. |
| tmux 준비 시간 초과 | [services/claude_tui/input.rs:417](../../../src/services/claude_tui/input.rs#L417) → `stranded_draft_is_ours` [services/claude_tui/input/draft_hold.rs:66](../../../src/services/claude_tui/input/draft_hold.rs#L66) | `AgentDesk` / `Person` / `Unread`·`None`·빈 입력창 | `clear_prompt_draft`로 정리 / `draft_recovery_hold` 보류 / 정리도 보류도 없음 | 남김: 보이는 사람 초안만 보류. 탈출: 초안이 사라지면 `watch_draft`가 깨운다. |
| tmux 정리 직전 재확인 | [services/claude_tui/input.rs:419](../../../src/services/claude_tui/input.rs#L419) → `clear_prompt_draft` [services/claude_tui/input/draft_hold.rs:86](../../../src/services/claude_tui/input/draft_hold.rs#L86) | `AgentDesk` / `Person` / `Unread`·`None`·빈 입력창 | 지움 / `cleanup_not_owned` 보류 / 지우지 않고 보류도 없음 | 바꿈: 재캡처가 판독 불가이면 `cleanup_not_owned`로 보류했다. 보이지 않는 글은 지우지 않을 뿐 보류하지 않는다. |
| tmux 준비 실패 분류 | [services/claude_tui/input.rs:428](../../../src/services/claude_tui/input.rs#L428), [services/claude_tui/input/preparation_hold.rs:142](../../../src/services/claude_tui/input/preparation_hold.rs#L142) → `composer_refusal` [services/claude_tui/input/draft_hold.rs:42](../../../src/services/claude_tui/input/draft_hold.rs#L42) | `Person` / `AgentDesk` / `Unread`·`None`·빈 입력창 | `draft_recovery_hold` / `agentdesk_prompt_in_composer` 보류 / 보류 없음 | 남김: 보이는 글만 보류. 탈출: 글이 사라진 캡처. |
| 자동 쓰기 승인 | `admit_automatic_write` [services/claude_tui/input/draft_hold.rs:22](../../../src/services/claude_tui/input/draft_hold.rs#L22) → `composer_admission` [services/claude_tui/composer_lock.rs:163](../../../src/services/claude_tui/composer_lock.rs#L163) | 보호 표지 없음 / 입력 없는 상자(인접 stash 표지 없음) / 사람 초안 / `Unread` / 그 밖의 미확정(인식한 stash가 있는 빈 상자) | 진행 / 표지 해제·진행([services/claude_tui/composer_lock.rs:188](../../../src/services/claude_tui/composer_lock.rs#L188)) / stash만 / 진행 / 보류([services/claude_tui/composer_lock.rs:207](../../../src/services/claude_tui/composer_lock.rs#L207)) | 바꿈: 상태줄로 footer를 못 읽으면 빈 입력창도 미확정이라 보호 표지가 끝나지 않았다. 이제 입력 없는 상자(`typed`가 거짓)가 보이면 끝난다. 테두리 위 줄이 비표준 상태줄(`✔ Update installed · Restart`, 폭이 맞지 않는 effort 줄)이라 `Stash::Unknown`이거나 placeholder가 측정한 모양이 아니어도 보류하지 않는다([services/claude_tui/busy_inject/screen.rs:203](../../../src/services/claude_tui/busy_inject/screen.rs#L203)). 보류는 테두리 위나 아래에 `› stashed`가 보이는 빈 상자와, 사람 초안이 났던 pane에서 글이 보일 때만이다. 탈출: stash 없는 입력 없는 상자 캡처. |
| tmux 시작 대화상자 Enter | `dismiss_startup_dialog` [services/claude_tui/input/draft_hold.rs:119](../../../src/services/claude_tui/input/draft_hold.rs#L119), 재확인 [services/claude_tui/input/draft_hold.rs:130](../../../src/services/claude_tui/input/draft_hold.rs#L130) | 보호 표지 보류 / 같은 대화상자 / 대화상자가 바뀜·안 보임(캡처 실패 포함) | 키 없이 끝 / Enter 1회 / 키 없이 끝(보류 없음) | 남김(tmux, 은퇴 대상): 대화상자 위 Enter만 보낸다. 다음 준비 패스가 다시 본다. |
| tmux 작업 공간 신뢰 메뉴 | `confirm_workspace_trust` [services/claude_tui/input/draft_hold.rs:149](../../../src/services/claude_tui/input/draft_hold.rs#L149), 판독 [services/claude_tui/input/draft_hold.rs:170](../../../src/services/claude_tui/input/draft_hold.rs#L170), 첫 확인 [services/claude_tui/input/draft_hold.rs:199](../../../src/services/claude_tui/input/draft_hold.rs#L199), 이동 뒤 확인 [services/claude_tui/input/draft_hold.rs:211](../../../src/services/claude_tui/input/draft_hold.rs#L211) | 같은 pin·같은 메뉴 / pin·메뉴가 바뀜 또는 캡처 실패 / 이동 키가 아직 안 먹음 | 방향키·Enter / `Err`(키 없음) / `Ok(false)` 재시도 | 남김(tmux, 은퇴 대상): 메뉴 선택 키는 확인된 메뉴 위에서만 보낸다. 탈출: 다음 준비 패스. |
| tmux 제어 입력 사전 확인 | [services/claude_tui/input/submission.rs:177](../../../src/services/claude_tui/input/submission.rs#L177) | 제어 입력이 있고 `Person`·`AgentDesk` / `Unread`·`Empty`·캡처 실패 | `NotReady` 거절 / 진행 | 남김(tmux, 은퇴 대상): 보이는 글 위에 제어 키를 치지 않는다. |
| 소유 입력 보류 분류 | [services/discord/queue_io/input_owner/effect.rs:291](../../../src/services/discord/queue_io/input_owner/effect.rs#L291) | 대기 사유 보류에서 모달 없음·빈 입력창 / 그 밖(캡처 실패 포함) | `ReadinessHeld` / 일반 `held` | 남김: 화면은 어느 보류 표지로 돌려줄지만 고른다. 보류 여부를 정하지 않는다. |
| `busy/herdr` `prepare` | [services/claude_tui/host_input/busy/herdr.rs:58](../../../src/services/claude_tui/host_input/busy/herdr.rs#L58), [services/claude_tui/host_input/busy/herdr.rs:59](../../../src/services/claude_tui/host_input/busy/herdr.rs#L59), [services/claude_tui/host_input/busy/herdr.rs:90](../../../src/services/claude_tui/host_input/busy/herdr.rs#L90) | `None` / 모달 / 사람 초안 / 그 밖 | stash 없이 진행 / `Veto::Modal`, 감시([services/claude_tui/host_input/busy/herdr.rs:63](../../../src/services/claude_tui/host_input/busy/herdr.rs#L63)) 캡처가 모달이면 `Blocked`, 모달이 아니거나 캡처 `None`이면 transcript 준비 증거로 `Ready`(증거 관측이 없으면 바로 `Ready`) / C-s stash 뒤 진행 / 진행 | 남김: 판독 실패는 보류가 아니다(12-08 결정). 모달 위 키는 대화상자 선택이 되므로 모달만 막는다. |
| `busy/herdr` `observation::read` | [services/claude_tui/host_input/busy/herdr/observation.rs:4](../../../src/services/claude_tui/host_input/busy/herdr/observation.rs#L4) | 읽지 않음 | 실행·출력·transcript만 본다 | 제거: 화면은 busy 판정 증거가 아니다. |
| `busy_inject` `before_paste_by` | [services/claude_tui/busy_inject.rs:458](../../../src/services/claude_tui/busy_inject.rs#L458) | 모달 / copy mode(소유 진입, [services/claude_tui/busy_inject.rs:482](../../../src/services/claude_tui/busy_inject.rs#L482)) / `None` / 그 밖 | `Veto::Modal` / `Veto::CopyMode` / park 없이 진행, 소유 진입은 `draft_unproven` 표시([services/claude_tui/busy_inject.rs:488](../../../src/services/claude_tui/busy_inject.rs#L488)) / park·`draft_unproven` 판정 | 남김(tmux 경로, 은퇴 대상): 모달과 copy mode만 막는다. copy mode에서 Enter는 제출이 아니라 복사다. |
| tmux 소유 감시 `screen_submits` | [services/claude_tui/busy_inject.rs:432](../../../src/services/claude_tui/busy_inject.rs#L432) | `before_paste_by` 통과(캡처 `None` 포함) / pane 없음 / 모달·copy mode | `Ready` / `pane.lost()` / `Blocked` | 남김(tmux, 은퇴 대상): 탈출은 모달·copy mode가 끝난 캡처. |
| tmux 대기 감시 `watch_draft`·`watch_current` | [claude_tui/readiness/mod.rs:826](../../../src/services/claude_tui/readiness/mod.rs#L826), 판정 [claude_tui/readiness/mod.rs:862](../../../src/services/claude_tui/readiness/mod.rs#L862) | 준비 증거와 캡처 실패 / 포커스 모달 / (`watch_draft`) `Person`·`AgentDesk` / `Empty`·`Unread` | `Ready` / `Unknown` / `Unknown` / `Ready` | 탈출 조건은 준비 증거와 함께 모달이나 읽히는 글이 사라지는 것이다. |
| tmux 유휴 제출의 첫 쓰기 승인 | [claude_tui/input/submission.rs:190](../../../src/services/claude_tui/input/submission.rs#L190) → [claude_tui/readiness/idle.rs:67](../../../src/services/claude_tui/readiness/idle.rs#L67) → [claude_tui/readiness/idle.rs:73](../../../src/services/claude_tui/readiness/idle.rs#L73) | 캡처 실패 / 포커스 모달 / stash 가능한 초안 / 그 밖 | stash 없이 진행 / `Veto::Modal`로 이번 쓰기를 막고 `watch_current` 등록([claude_tui/input/submission.rs:193](../../../src/services/claude_tui/input/submission.rs#L193)) / 허용되면 stash / 진행 | 이전 `watch_modal`의 캡처 실패 대기를 공용 감시로 교체했다. 소스 준비 증거가 있으면 캡처가 없어도 깨운다([claude_tui/readiness/mod.rs:862](../../../src/services/claude_tui/readiness/mod.rs#L862)). |
| legacy Herdr busy 주입 `judge` | [services/discord/health/turn_deliver/inject/herdr.rs:159](../../../src/services/discord/health/turn_deliver/inject/herdr.rs#L159) ← `inject.rs` 호출 → `turn_deliver.rs` start-or-queue | 캡처 실패 / 모달 / 보호 표지·초안·정확한 빈 입력창 아님 / 화면이나 transcript에 busy 없음 / 그 밖 | `PaneUnavailable` 거절 / `Modal` 거절 / `draft` 거절 / `NotBusy` 거절 / Enter로 줄 세움 | 남김(base와 같음, 이 조각에서 바꾸지 않음): 거절은 보류가 아니라 start-or-queue로 넘어간다. 화면 판독 실패도 거절 사유라 0개 계약 밖이다. |
| `hold_bound/witness` `observe` | [services/discord/queue_io/input_owner/hold_bound/witness.rs:63](../../../src/services/discord/queue_io/input_owner/hold_bound/witness.rs#L63) | 읽지 않음 | transcript 종료 증거만 본다 | 제거: 화면은 종료 증거가 아니다. |

### TLC 결과(transcript 정책)

| cfg | 기대 위반 | 실제 위반 |
|---|---|---|
| `HerdrInputHoldTranscriptResidue`(읽히는 우리 잔류 본문, Enter 거절) | 없음 | 없음 |
| `HerdrInputHoldTranscriptUnreadAfterKeys`(지움 키 뒤 입력창 판독 불가) | 없음 | 없음 |
| `HerdrInputHoldMutNoResidueClear`(대조: 만료 해제가 잔류 본문을 지우지 않음) | `NoReleaseOnResidue`, `LaterInputStarts` | `NoReleaseOnResidue`, `LaterInputStarts` |
| `HerdrInputHoldMutKeepOnUnreadAfterKeys`(대조: 키 뒤 판독 불가에서 보류 유지) | `HoldEventuallyReleased`, `LaterInputStarts` | `HoldEventuallyReleased`, `LaterInputStarts` |
| `HerdrInputHoldUnreadable` | `NoPasteOverResidue` | `NoPasteOverResidue` |
| `HerdrInputHoldRestartUnreadable` | `NoPasteOverResidue` | `NoPasteOverResidue` |
| `HerdrInputHoldEnqueueFail` | `NoPasteOverResidue` | `NoPasteOverResidue` |

이 절의 이전 실행은 45개 cfg를 확인했다. 현재 `expected.tsv`에는 신규 만료 시나리오 2개를 포함해 47개가 등록되어 있다.

### 3회차 회귀 검증

| TLC cfg | 수정 전 위반 | 수정 후 위반 |
|---|---|---|
| `HerdrInputHoldExpiryScreen` | `HoldEventuallyReleased`, `NoPasteOverResidue`, `NoReleaseOnResidue` | 없음 |
| `HerdrInputHoldExpiryRestart` | `NoHumanTextDeleted` | 없음 |

tla2tools 1.7.4에서 신규 2개 설정과 기존 6개 설정(`EnqueueFail`, `RestartInFlightSend`, `RestartUnreadable`, `TranscriptResidue`, `TranscriptUnreadAfterKeys`, `Unreadable`)의 수정 후 결과가 기대와 일치했다.

- ① `hold_resolve_current_work_in_input_and_history_clears_at_expiry`는 유휴 입력창과 스크롤백에 `current work`가 있어도 정확한 Backspace 수로 프레임을 지우고 보류를 해제하는지 확인한다.
- ① `hold_resolve_crash_before_clear_preserves_a_new_bracket_draft`는 33자 프레임의 첫 묶음 전 프로세스 중단 뒤 새 `[` 초안에 Backspace가 0개인지 확인한다.
- ① `hold_resolve_clears_its_frame_below_an_effort_row_before_the_next_input`는 폭 46 Herdr 소켓 시험에서 잔류 프레임 전체를 지운 뒤 다음 Paste와 Enter가 한 번씩 전송되는지 확인한다.
- ② 기존 `claude_hold_expiry_clears_only_its_own_frame_batch_by_batch`는 쓰기 직후 중단에서 `[32]` 다음 `[32, 26]`으로 이어지는지, 실제 busy footer와 모달에서 키 0개로 보류를 해제하는지 확인한다.
- ② 기존 `an_unmeasured_effort_row_never_proves_a_parkable_draft`는 effort 행에서 stash가 미확정이며 C-s를 허용하지 않는지 확인한다.
- ⑥ `HerdrInputHoldExpiryScreen`은 만료 보류 해제와 섞인 제출 방지를 확인한다.
- ⑥ `HerdrInputHoldExpiryRestart`는 짧은 사람 초안 보존과 재시작 뒤 프레임 접두부 정리를 확인한다.

### 독립 리뷰 대응

| 파일군·지적 | 대응 |
|---|---|
| 2-1 P1 실제 Discord 헤더가 잘림 | 본문 지움 묶음을 헤더 경계에서 멈추고, 32자를 넘는 헤더만 남으면 Ctrl-U 한 키로 지운다. `claude_hold_expiry_clears_only_its_own_frame_batch_by_batch`에 18자리 Discord ID를 사용해 렌더 지연과 응답 유실에서 모두 정리를 재개하는 사례를 추가했다. |
| 1-1 P2 TLC 초안 보존 공허참 | `NoHumanTextDeleted`가 재시작 후 사람의 `[`가 실제 composer에 남는지 직접 검사한다. 이전 RED 전이는 `a32cc2d7e3`에 보존되어 있다. 대조군은 실행하지 않았다. |
| 1-2 P2 코드 좌표 | 파일 신원 비교와 화면 진입점 링크를 실제 분기 줄에 맞췄다. |
| 1-3 P2 cfg 수 | 이전 실행 45개와 현재 등록 47개를 구분했다. |
| 2-2 P2 모달·busy 중 해제 뒤 잔류 | 만료 보류의 비보류 계약을 유지했다. 모달 종료 뒤에만 실행하는 정리에는 새 입력을 막는 보류와 별개로 만료 후 정리 근거를 저장하는 설계가 필요하다. 이 경우 사용자가 잔류 본문을 직접 지울 때까지 후속 입력이 막힐 수 있다. |
| 2-3 P2 시험 이름·주석·삭제 사유 | Herdr 준비 시험 이름과 주석을 transcript 계약에 맞췄고, 복원한 예약 시험의 삭제 사유를 제거했다. |
| 3-1 P2 접힌 paste footer | 일반 footer에서만 정확한 본문을 읽는다. 기존 만료 정리 표 시험에서 접힌 paste에는 지움 키 0개를 확인한다. |
| 3-2 P2 stash 보호 표지 조기 해제 | 빈 상자도 인접 위·아래 stash 표지를 확인한다. 기존 draft guard 시험에 suffix를 포함한 두 방향을 넣었다. |
| 3-3 P2 초안 시험이 Unread 분기만 탐 | 정상 footer를 붙여 글이 `Person`으로 읽히고 자동 작업이 `Held` 또는 `StashOnly`인지 확인한다. |
| 3-4 P2 예약 정산 회귀 삭제 | ② `hold_resolve_enter_refused_from_real_reserve_clears_paste_settles_reservation_next_input_submits_once`를 현재 만료 계약에 맞춰 복원했다. 실제 readiness 예약을 넘겨 후속 제출 1회와 다른 세션의 예약 보존을 확인한다. |

### PR #8915 CI 실패 4건 판정

`origin/main`(`c013e4576f`)을 병합한 뒤 각 시험을 `origin/main`·수리 전(`631141e5c6`)·수리 후에서 GCP로 돌려 갈랐다. `origin/main`에서는 5건 모두 통과했다.

| 시험 | 판정 | 근거와 처리 |
|---|---|---|
| `readiness_tests.rs` `a_timed_out_hold_tells_an_unmoved_idle_source_from_a_running_turn` | 계약 변경(시험 갱신) | `idle::shows_no_turn`이 빈 화면을 더는 판독 불가로 보지 않는다(#8832 `7faabbeb2f`·`d6255e1c7e`, 판독 실패는 보류 사유 아님). 빈 화면 기대를 `Unproven(Refused)`로 바꾸고, 도는 턴이 보이는 화면은 `Waits(Screen)`로 남는 사례를 더했다. |
| `claude_row_claim_tests.rs` `owned_entry_sends_no_key_on_a_screen_it_cannot_prove_submits` | 계약 변경(시험 갱신) | `before_paste_by`가 캡처·모드 판독 실패에 `ScreenUnread`를 내지 않는다. `fail.cap.1`·`fail.mode`는 `Injected`(키 2개), 복사 모드는 `CopyMode`·키 0개 그대로다. |
| `capture_race` 후속 실행(`..._not_retired_or_discarded_by_the_old_probe_pg`) | 제품 회귀(복원) | 진단 출력 `result=Ok(()) sends_delta=2`: 옛 탐침이 사라진 pane에 붙여넣기와 Enter를 보냈다(#8832 `d0bd0b9477`가 판독 실패 거절을 통째로 없앤 탓). 판독이 실패하고 완전한 스냅샷이 pane을 보여 주지 않으면 `NotSent(PaneUnavailable)`로 쓰지 않는다([services/claude_tui/host_input/busy/herdr.rs:60](../../../src/services/claude_tui/host_input/busy/herdr.rs#L60)). |
| `capture_race` 미확인 스냅샷(`..._does_not_retire_or_discard_pg`) | 제품 회귀(복원) | 위 수리에 더해, 감시가 읽는 busy 관측도 같은 조건(판독 실패+pane 미확인)에서 `HeldReason::PaneUnproven`으로 보류한다([services/claude_tui/host_input/busy/herdr/observation.rs:15](../../../src/services/claude_tui/host_input/busy/herdr/observation.rs#L15)). 감시는 `Keep`으로 남아 퇴역·폐기가 없다. |

- 후속 입력 퇴역·폐기 방지 불변식은 약화하지 않았다. 두 복원은 판독 실패 **그리고** pane 미확인일 때만 걸리고, 스냅샷이 pane을 보여 주는 판독 실패는 그대로 진행한다(`owner_herdr_failed_pane_read_still_submits_once`의 고정값이 바인딩된 pane을 스냅샷에 보이게 했다).
- 같은 묶음의 `a_pane_lost_after_early_busy_capture_rejudges_the_idle_front_once_pg`(CI 목록 밖, 수리 전 실패)와 `an_input_before_source_promotion_wakes_once_on_its_authentic_hook_pg`도 수리 후 통과한다.
- 미해결(범위 밖, 후속): `external_herdr_http_driver_rechecks_idle_after_its_new_reservation_pg`는 `origin/main`에서 통과, 수리 전부터 이 가지에서 실패한다. proof만 기다리는 `when_idle`이 owner의 head 기록보다 먼저 예약해, 시험이 head 소유 중 예약에 거는 훅이 걸리지 않는다. 키 전 `reservation.current()` 재검사는 그대로다. 시험 훅 재설계 또는 예약·head 기록 순서 정리가 필요하다.

### PR #8915 잔여 CI 실패 4건 판정(10건 전수)

| # | 시험 | 판정 | 근거와 처리 |
|---|---|---|---|
| 5 | `an_unread_pane_after_a_settled_stop_never_holds_the_next_input` | 제품 회귀(복원) | main 계약(`b8354e80e3`): 정착된 stop 뒤 남은 `Press Enter to confirm` 글은 보류 사유가 아니다. `unread_after_settled_stop`이 넓은 interactive-modal 판정 대신 실제 대화상자·effort 선택기만 덮인 것으로 본다([services/claude/herdr_turn/composer.rs:242](../../../src/services/claude/herdr_turn/composer.rs#L242)). 선택기는 계속 보류한다. |
| 7 | `external_herdr_http_driver_rechecks_idle_after_its_new_reservation_pg` | 제품 순서 회귀(복원) | proof만 기다리는 `when_idle`이 화면 판독보다 먼저 예약했다. main처럼 증명이 생긴 뒤 화면을 한 번 읽고 그다음 예약하며, 그 판독을 붙여넣기 판정에 쓴다([services/claude/herdr_turn/composer.rs:172](../../../src/services/claude/herdr_turn/composer.rs#L172)). 증명 없는 판독은 여전히 없고 판독은 1회다. 판독 뒤 시작한 턴은 키 전 `reservation.current()`에서 걸린다. |
| 8 | `input_hold_notice_is_one_row_per_hold_with_resend_guidance_pg` | 계약 변경(시험 갱신) | #8832 `2365c7e08e`가 만료 보류를 늘 미전달로 풀며 안내문을 "미전달로 처리했습니다 … 새 메시지로 보내 주세요"로 바꿨다. 시험이 새 문구를 본다. |
| 9 | `a_dialog_over_an_unproven_front_holds_and_wakes_once_proven_and_dismissed` | 계약 변경(시험 갱신, CODEX-AUDIT-0133 ①) | 증명 없는 첫 화면 판독을 없앴으므로 증명 없는 front 위 대화상자는 `Waits(Modal)`로 이름 붙지 않고 `herdr_composer_not_ready`(`modal: false`)로 키 없이 보류된다. 증명이 생기고 대화상자가 닫히면 깨어나 한 번 제출하는 흐름은 그대로 검증한다. 사용자 안내는 "승인 창 응답 대기" 대신 일반 대기 안내가 된다. |

### 배포 직후 관측 계획

- 대상: 배포 직후 업데이트 알림 상태줄이 보이는 Claude Herdr 채널 1개 이상과 일반 채널 1개.
- 방법: 사람이 각 채널에 10턴씩 입력한다. 이 중 2턴은 앞 턴이 도는 동안 보내 busy 경로를 지나게 한다.
- 기록: 턴마다 `herdr turn: input hold released`·`herdr_input_hold_pending`·`input hold still in flight` 로그와 `runtime/herdr_input_holds` 파일 수를 본다.
- 합격선: 영구 보류 0건(보류는 모두 15초 만료 또는 전달로 풀림), 같은 입력 2회 제출 0건, 풀린 뒤 입력창에 우리 프레임이 남은 턴 0건.
- 불합격이면 해당 채널을 tmux 호스트로 되돌리고 그 턴의 로그를 이슈에 남긴다.

## #8081 Herdr 첫 키 전 구조 판정

Herdr 첫 입력의 대기 창 끝은 화면의 busy 문구를 읽지 않는다. 현재 실행의 훅(SessionStart·Stop 원장), transcript 꼬리, 우리 예약(`pending`·compact)만 양성 증거다. 재시작으로 Stop 훅의 continuation 래치를 잃은 턴은 transcript 꼬리의 `stop_hook_summary`(`hookAdditionalContext`가 있고 `preventedContinuation=false`)를 같은 fence로 읽어 `Waits(Fenced)`로 앞에 둔다(`evidence.rs` `Tail::continuing`, 시험 `a_restart_during_a_continuing_turn_holds_the_front_and_delivers_after_it`). 이전에는 이 경우를 화면의 `Working…`만 잡았다. 양성 증거가 없으면 기존 `Unproven` 미전송 정산으로 간다. 모달·실제 초안·실행 불일치·취소 보호는 그대로다. 비-Herdr tmux 준비(`readiness/wait.rs`)의 `Waits(Screen)`은 이 조각 범위 밖이라 그대로 둔다.

### 수정 전후 결과 (TLC, `InputPath` → `ClaudeReadiness`, N=1)

| cfg | Mut | 수정 전 코드에 해당 | 결과 | 기대 |
|---|---|---|---|---|
| `InputPathReadyHerdrFooterBefore.cfg` | `ready-herdr-footer-before` | 예(옛 footer가 `HerdrScreenHolds`로 보류, 깨움 없음) | `ReadyPendingEventuallySettles` 위반 | 위반(RED) |
| `InputPathReadyHerdrFooterAfter.cfg` | `ready-herdr-footer-after` | 아니오(수정 후) | 오류 없음, 35,088 distinct | 통과(GREEN) |
| `InputPathReadyHerdrFooterStaleReservation.cfg` | `ready-herdr-footer-stale-reservation` | 뮤턴트: 재실행 뒤 옛 예약으로 키 | `ReadyNoStaleReservationKey` 위반 | 위반 |
| `InputPathReadyHerdrFooterModalBypass.cfg` | `ready-herdr-footer-modal-bypass` | 뮤턴트: 대화상자 아래 예약 | `ReadyNoModalKey` 위반 | 위반 |

수정 후 모드는 `ReadyNoDuplicate`(키 최대 1회)·`ReadyRetainedOnce`·`ReadyExpiryOnlyUnproven`·`ReadyNoHumanDraftExecution`·`ReadyNoStaleReservationKey`·`ReadyNoModalKey`를 모두 지킨다. 기존 `InputPathReadyIdleRestart{Before,After}`·`InputPathReadyModalWatch{Before,After}`·`ClaudeReadinessTrustFixed`는 기대 그대로다.

### 전이별 코드 좌표

| TLA 전이 | 코드 |
|---|---|
| `Hold(i)`(증거 없음·모달) [ClaudeReadiness.tla:323](ClaudeReadiness.tla#L323) | 기한 전 대기 [services/claude/herdr_turn/composer.rs:173](../../../src/services/claude/herdr_turn/composer.rs#L173), 모달 보류 [composer.rs:207](../../../src/services/claude/herdr_turn/composer.rs#L207) |
| `Expire(i)`(기한, `~HerdrScreenHolds`) [ClaudeReadiness.tla:334](ClaudeReadiness.tla#L334) | `expired` 끝 [services/claude_tui/readiness/watched.rs:265](../../../src/services/claude_tui/readiness/watched.rs#L265) → [composer.rs:195](../../../src/services/claude/herdr_turn/composer.rs#L195) → `held` [discord/queue_io/input_owner/effect.rs:236](../../../src/services/discord/queue_io/input_owner/effect.rs#L236) → `run` 미전송 정산 [effect.rs:120](../../../src/services/discord/queue_io/input_owner/effect.rs#L120) |
| `HerdrScreenHolds`(수정 전만) [ClaudeReadiness.tla:217](ClaudeReadiness.tla#L217) | 삭제된 `Waits(Screen)`·`own_turn` `Retained` 화면 판독 |
| `Prepare(i)`(예약) [ClaudeReadiness.tla:354](ClaudeReadiness.tla#L354) | `observe_restored`→`reserve` [composer.rs:174](../../../src/services/claude/herdr_turn/composer.rs#L174) |
| `Revoke`(실행 세대 불일치) [ClaudeReadiness.tla:393](ClaudeReadiness.tla#L393) | `reservation.current()` [composer.rs:221](../../../src/services/claude/herdr_turn/composer.rs#L221), `ConfirmedTurn`·`start` 대조 [watched.rs:183](../../../src/services/claude_tui/readiness/watched.rs#L183) |
| `Submit`(키 1회) [ClaudeReadiness.tla:396](ClaudeReadiness.tla#L396) | `send()`·`reservation.sent()` [composer.rs:225](../../../src/services/claude/herdr_turn/composer.rs#L225) |
| `HerdrRelaunch` [ClaudeReadiness.tla:577](ClaudeReadiness.tla#L577) | 새 nonce의 `Source`가 바뀌면 `SourceMoved` [watched.rs:183](../../../src/services/claude_tui/readiness/watched.rs#L183) |
| `HerdrDialogOpens`/`HerdrDialogCloses` [ClaudeReadiness.tla:584](ClaudeReadiness.tla#L584) | `modal_open` [composer.rs:236](../../../src/services/claude/herdr_turn/composer.rs#L236), 깨움 `held_input_screen` [services/claude/herdr_turn/first_input.rs:686](../../../src/services/claude/herdr_turn/first_input.rs#L686) |
| `IdleWake`·`Observe`(wake) [ClaudeReadiness.tla:429](ClaudeReadiness.tla#L429), [ClaudeReadiness.tla:294](ClaudeReadiness.tla#L294) | 보류 감시 등록 [first_input.rs:388](../../../src/services/claude/herdr_turn/first_input.rs#L388) |

### 첫 시도·기한·wake·취소 진입점 전수표

| 종류 | 진입점 | 화면 판독 | 결과 |
|---|---|---|---|
| 첫 시도 | `write` [first_input.rs:243](../../../src/services/claude/herdr_turn/first_input.rs#L243) → `composer::run_ready` [first_input.rs:349](../../../src/services/claude/herdr_turn/first_input.rs#L349) → `when_idle` [composer.rs:159](../../../src/services/claude/herdr_turn/composer.rs#L159) | 증명·예약 뒤 1회(모달·초안 보호만) | 키 최대 1회 |
| 기한 | `wait_for` 시간 초과 → `watched.expired(\|\| None)` [composer.rs:188](../../../src/services/claude/herdr_turn/composer.rs#L188) | 없음 | `Requiet`(짧은 창) / `Unproven` 정산 / `Waits(Running·Fenced·Pending·Compact·SourceMoved·…)` / 보류 키 전이 아니면 `Refused`→`OwnTurn` |
| wake | `held_input_screen` [first_input.rs:686](../../../src/services/claude/herdr_turn/first_input.rs#L686)(transcript 준비 뒤에만 캡처), 보류 레코드 감시 `hold_resolve::watch` [first_input.rs:366](../../../src/services/claude/herdr_turn/first_input.rs#L366) | 준비 증명 뒤에만 | 다시 첫 시도 |
| 취소 | 시작 전 [composer.rs:146](../../../src/services/claude/herdr_turn/composer.rs#L146), 대기 중 `WaitStop::Cancelled` [composer.rs:184](../../../src/services/claude/herdr_turn/composer.rs#L184), 키 뒤 `Cancelled { confirmed: 0 }` [composer.rs:228](../../../src/services/claude/herdr_turn/composer.rs#L228) | 없음 | 키 0, 예약 `not_sent` |

`InteractiveSessionHost::submit` 구현(Herdr·hc)은 바꾸지 않았고 호출부에 호스트 종류 분기를 더하지 않았다. tmux는 은퇴(#8709)라 대상이 아니다.

## 한계 (설계 6장 A1~A16로 넘김)

- 판독 가능 관문과 무손실 본문 복원의 정확성(A1·A4), 정착·receipt 창 길이(A3. 개정 5부터 창은 시간만 보며 transcript가 창보다 늦게 와도 "미전달"로 잘못 판정하지 않는다), digest 대조(A5), 해제 단위가 이 입력의 예약만 정산하는 것(A1·A2), owner scope 안 감시 등록(A8), `NotDurable` 재시도(A9), 재시작 뒤 `recovery` 울타리(A12), 지움 키와 사람 입력이 같은 순간에 겹치는 경합(A15)과 결과 기록의 원자성(A16)은 가정이며 S1 시험이 증명한다.
- 보류 둘, 다른 입력 B 하나, 재시작 1회, enqueue 실패 1회, 사람의 우리 글 Enter 1회까지만 다룬다. 큐·front 번호는 기존 모델이 맡는다.
- `/clear`·새 incarnation·herdr 서버 교체·tmux 복귀와의 교차는 모델에 없다. Codex 첫 입력의 source 미확정 단계(A14)도 없다.

## 다시 만들기

```sh
export TLA2TOOLS=~/.local/share/tla2tools/tla2tools-1.7.4.jar JAVA=/opt/homebrew/opt/openjdk/bin/java
for c in docs/statecharts/input-single-path/HerdrInputHold*.cfg; do
  n=$(basename "${c%.cfg}")
  ~/.claude/skills/statechart/scripts/statechart docs/statecharts/input-single-path/HerdrInputHold.tla \
    --config "$c" --out "<새 폴더>/$n"
done
```

차트 이름표는 레인 실행 폴더의 보기 모듈(`--view`)로 붙였다. TLC 판정은 보기 모듈과 무관하다.

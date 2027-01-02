# 게시가 불확실한 표시 뒤의 답변

[재시작 설계](../../design/i8834-official-protocol-relay.design.md#84-dcserver-재시작) · [차트](PostRecovery.chart.mmd) · [모델](PostRecovery.tla)

도구·생각 표시를 보낸 직후 응답을 잃은 시점부터 다룬다. 뒤에 전달할 발화가 생기거나 종료 계획을 저장하면 확인할 수 없는 표시만 원문과 함께 닫는다. 같은 턴 안에 있는 필수 출력은 순서대로 보낸다. 첫 조회조차 실패한 미전송 텍스트는 독립적인 이력 조회도 실패하면 보존한다. 읽기는 되지만 쓰기가 계속 거절되는 동안에는 표시가 여러 개 빠질 수 있다.

## 진입점 전수표

아래 경로는 `src/services/` 아래다. A는 `chat/answer/agy/`, D는 `discord/answer_port/`, O는 `tui_o/`다. 공식 방식의 Claude·Codex·agy와 agy 화면은 A를 거친다. Claude·Codex 화면은 O의 채널별 원장을 쓴다. 스레드도 목적지와 발신 봇을 기준으로 자기 글만 확인한다.

| 시작 사건 | 운영 경로와 판정 |
|---|---|
| 일반·헤드리스 입력과 재개 | `chat/input/start/intake_turn/agy_recorded.rs:498–515,583–622` → `A/producer.rs:1269–1303,1533–1570`에서 실제 종료를 확인한다. |
| 도구 변경·번역 완료 | `A/producer.rs:1508–1522` → `A/live.rs:394–404,454–473,519–536`에서 닫힌 위치는 재개하지 않는다. |
| 기동·재연결·채널 인계 | `discord/connect/spawns.rs:234–258`, `discord/connect/recovery_flush.rs:17–52` → `D/agy/recovery.rs`의 `adopt_restarted_turns`, `recover_pending` → `A/recovery_ports.rs:118–157`. |
| 주기 복구·전체 확인 | `discord/connect.rs:136` → `discord/connect/spawns.rs:212–221,261–299` → `D/agy/recovery.rs:33–82`. 세 공급자의 에이전트 봇도 확인한다. 입력 재수집과 유휴 세션 정리 대상은 유지한다. |
| 실행 중인 공식 중계·agy 화면 | `A/boot_recovery.rs:295–329,402–418` → `A/recovery.rs:205–329,610–632`. 읽기와 게시를 함께 진행한다. |
| 종료 계획이 있는 턴·중계 없는 복구 | `A/boot_recovery.rs:421–429,483–533` → `A/recovery.rs:864–923`. 보유 중인 잠금과 실행 정보를 그대로 넘겨 한 번 순회한다. |
| 자율 턴·직접 입력한 agy 화면 | `A/autonomous.rs:198–251,308–379`, `A/autonomous/screens.rs:151–191`. 종료 전 일시 보류에도 다음 변화를 관찰한다. |
| 기록형 실제 전송·조회 | `A/recovery_ports.rs:45–110`, `D/agy.rs:74–84,109–193,211–230`, `discord/answer_port.rs:260–348`. 소유권·저장 실패는 중지한다. |
| Claude·Codex 화면 전송·재시작 | `O/store/ledger/piece.rs:115–121`, `O/store/ledger.rs:474–500`, `O/writer/deliver.rs:793–965`, `O/writer/deliver/prepared.rs:277–316`. 요약 외 도구와 첫 조각에 생각 표지가 있는 글에만 적용한다. 과거 거절도 같은 판정이다. 재시작한 생각은 한 번 조회해 유일한 글의 번호를 채택한다. 도구 줄은 조회하지 않는다. |
| 화면의 지연·재시도·재게시 | `O/writer/actor/expiry.rs:106`, `O/writer/local_retry.rs`의 `retry_local_with_boot_hold`, `O/repost/runner.rs:546–555`, `O/writer/stale_backlog.rs:379–399`. 두 시점 확인 뒤 전송 직전에 원문에서 답변으로 확인한 키를 보호한다. 종료한 생각은 원장에 제외를 기록한다. 열린 턴의 생각 표시도 다시 보내지 않으며 출처 미확인 처리는 유지한다. |
| 취소·명시적 초기화·완료 확인 | `A/boot_recovery.rs:615–633,741–742`, `A/recovery.rs:663–742`, `O/store/agy_delivery.rs:329–335,607–632`. 초기화는 턴을 포기하며 전송 성공으로 기록하지 않는다. |

## 모델 전이와 구현

| 사건 | 다음 상태와 근거 |
|---|---|
| Init | 표시를 인계했으나 메시지 번호가 없다. `A/replay.rs:590–630`와 `O/store/agy_delivery.rs:245–273`에서 요청 전에 기준점과 봇을 저장한다. |
| Seal | `A/producer.rs:1551–1569`, `A/recovery.rs:314–329,371–373`, `A/autonomous.rs:373–379`에서 종료 시 먼저 봉인한다. |
| Close | `A/live.rs:963–1006`에서 표시만 닫는다. 첨부는 `A/replay.rs:552–567`의 기존 이미지 종결을 쓴다. `O/store/agy_delivery/cards.rs:34–102`, `O/store/agy_delivery.rs:743–763`에서 형식 12와 원문·위치·봇을 검증한다. |
| Speak · ConfirmSpeech | `A/live.rs:429–432,617–638,940–944,1008–1029`과 `O/store/agy_delivery/cards.rs:22–32`. 본문에서 차감한 발화는 영수증이 있고 대기 중 수정이 없어야 끝난다. |
| Post | `A/recovery.rs:887–923` → `A/replay.rs:369–422,486–522,569–630`. 발화와 이전 조각을 확인한 뒤 다음 필수 조각을 인계한다. |
| Late · Confirm | 늦은 도착은 외부 사건이다. `A/replay.rs:633–664,726–777`에서 사용한 번호와 같은 봇의 닫힌 동일문을 제외하고 직접 응답 또는 유일한 이력 증거로 확인한다. |
| Absent · Retry | `O/repost/probe/mod.rs:154–178,229–264`, `A/replay.rs:659–663,749–804`에서 두 차례의 완전한 부재 증명 후에만 한 번의 재전송 한도를 사용하고 준비 상태를 함께 저장한다. |
| Restart | `A/live.rs:863–896`, `A/replay.rs:541–550,746–752,903–929`. 소유 세대가 바뀌면 이전 응답과 부분 조사를 신뢰하지 않는다. 저장한 종결과 사용한 한도는 유지한다. |
| Release · StartNext | `A/replay.rs:423–482`의 정산·임대 반환·큐 확인을 순서대로 거친다. 후속 입력이 있을 때는 인계 증거를 요구한다. |
| 정지 | `A/replay.rs:69–90,650–666,767–804`에서 증인 부재, 복수 후보, 두 번째 불명은 자동 재전송으로 풀지 않는다. |

## 검사 범위와 결과

두 소유 세대, 부모 또는 스레드, 표시 한 장, 중간 발화 유무, 같은 문구의 답 두 조각, 표시와의 문구 충돌 여부, 후속 입력을 모델링했다. 0번은 표시, 1·2번은 각 답의 번호다. 차트에는 조각 반복과 조회 중 대기를 합쳐 그렸다. 소유자가 안정되면 실행 가능한 종료·표시 종결·발화 시도·답 시도·정산·인계가 결국 실행된다고 가정한다. 이력 증거가 반드시 생긴다고 가정하지 않는다.

| TLC 2.19 구성 | 고유 상태 / 생성 수 | 결과 |
|---|---|---|
| [수정 전](PostRecoveryBefore.cfg) | 32 / 72 | 종료 저장 → 재시작 → 미확인 표시에서 무한 대기. `DisplayCannotBlockAnswer` 위반. |
| [수정 후](PostRecovery.cfg) | 704 / 1,888 | 중복 금지, 발화 보존, 영수증 귀속, 조기 인계 금지와 전이·진행 속성 다섯 가지 모두 통과. |

두 번째 완전한 부재 확인 뒤 원래 요청이 새로 수락되지 않는다고 가정했다. 조회 권한과 시간 간격, 동일 밀리초의 글 번호, 원격 보관 기간, 저장소 장애는 실제 판정기가 처리하며 모델에서 증명의 성립 여부로 추상화했다. `OnlyOwnerWrites`는 이전 세대의 직접 응답으로 영수증을 확정하는 경우를 검사한다. `DisplayCannotBlockAnswer`는 첫 답을 시도하거나 필수 발화 자체가 불명인 지점까지의 진행이다. 개별 발화·답이 끝내 확인되지 않을 수 있다. 이 모델은 기록형의 판단을 검사하며 화면 원장의 지연 시간과 별도 승인 절차는 다루지 않는다.

이 디렉터리에서 TLC의 `-workers 1 -config PostRecoveryBefore.cfg PostRecovery.tla`와 `-workers 1 -config PostRecovery.cfg PostRecovery.tla`로 비교한다. 측정한 종료 코드는 각각 13과 0이다.

# 채택된 결과 스레드의 다음 루틴 실행 (#8372 S2)

코드 기준 `97439939b77b5888ebe1beb4e804d7cee7280baa` 위의 S2-4(R·J·W·M). visible process 루틴의 다음 실행이 O 가 채택한 스레드에서 게시되는지, 못 쓰는 스레드를 옮기는지, 그 스레드의 사람 세션과 호스트 기억을 건드리지 않는지만 본다. failed 뒤의 알림과 예정 건의 재claim 은 모델 밖이다.

## 계약

- 시작과 본문 게이트는 같은 규칙을 쓴다: Committed·Deferred(late)·parked 는 받고 Held·Pending·parked 가 아닌 Released 는 거절한다. O 의 판정은 바꾸지 않는다.
- visible 실행은 자기 키로 cold start 하고 결과는 그 스레드의 대화에 남는다. 자기 키의 호스트 판정은 스레드의 호스트 기억에 적지 않는다.
- 고정을 저장하지 못한 새 스레드에서는 provider 를 시작하지 않는다.
- **재시작 뒤 복원은 저장된 본문을 게시하고 그 run 은 succeeded 가 되지 않는다.** 게시에는 중단 꼬리말이 붙고 완료 증거(transcript)는 쓰지 않는다. 다른 수용 문장은 재시작이 없는 실행의 보장이다.

## 설정

`Gate`·`RollGate` 는 W, `Reader`·`Roll` 은 R, `Judge` 는 J, `Pin` 은 M, `RestartAt`·`RecoverDone` 은 복원이다.
`Before*` 는 수정 전, `Mid*` 는 조각 사이, `After*`·`RestartOnWPublishes` 는 네 조각 뒤, `Rollback*` 는 W 를 뺀 재시작, `Mut*` 는 한 조각을 뺀 뮤턴트다.

`scripts/ci/statecharts_tlc.py`(tla2tools 1.7.4) 40cfg: GREEN 12 / 기대 RED 28, 설정별 기대는 `expected.tsv`. 23.7초, 최대 10,212 상태.

- W 를 되돌린 재시작은 저장된 본문을 게시하지 못한다(`RollbackGatePublishes` RED). 되돌리기 하한은 W 포함이고 W 가 있는 동안 R·J 를 유지한다.
- R 을 가르는 설정은 `MutReuseWithoutReader` 하나다(live 결과가 대화에 남지 않음).

## 한계

- 복원 게시 뒤 같은 예정 건이 새 run 으로 다시 claim 되어 글이 두 번 나올 수 있다. `schedule` 이 없고 스크립트가 다음 시각을 정한 루틴이 본문 저장과 transcript 저장 사이에서 재시작될 때다(관측 0/62). 모델의 `BodyOnce` 는 run 하나의 게시만 센다.
- 재시작은 한 번이다. 세 번째 복원 시도의 강제 삭제와 세대·나이에 따른 제거는 없다.
- 저장 실패가 두 run 에 걸치면 run 마다 빈 스레드 하나가 남는다(`AfterPinSafe` 는 `OneReplacement` 를 보지 않는다).

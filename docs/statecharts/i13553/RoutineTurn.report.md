# #13553 예약 입력 뒤 답변 실패와 같은 세션 1회 답 전용 재시도

[차트](RoutineTurn.chart.mmd) · [모델](RoutineTurn.tla)

예약 입력을 수용했다는 것은 AI의 답을 받았다는 뜻이 아니다. 입력 수용 기록과 정확히 연결된 턴의 종료 기록을 구별한다. 서로 다른 턴이나 근거가 불명확한 응답은 해당 예약의 생성 실패로 정산하지 않는다.

Claude·Codex·Antigravity 공통 ACP 경로에서 예약 입력 턴이 제공자 생성 오류나 도구 실행 뒤 빈 응답에 부딪히면 새 대화로 예약을 처음부터 다시 돌리지 않고 같은 열린 세션에서 답만 다시 쓰게 딱 1회 재시도한다. 재시도 중에는 권한 요청을 모두 거절하고 도구 호출이 보이면 즉시 중단해 최종 실패로 확정(`succeeded`로 남기지 않음)하며, Claude·Codex는 권한 모드 제한(`default`·`read-only`)을 병행한다. 단, `agy`(Antigravity)는 묻지 않고 허용된 도구가 중단 전에 이미 실행될 수 있는 한계가 있으며, 이 경우에도 도구 호출이 관측되면 즉시 중단하고 실패로 확정한다. 성공하면 `retry_count`·`attempts`에 1회 재시도 이력을 남기고 완료로 정산하며, 재시도까지 실패하거나 시작 전·보관·비재시도 오류가 나면 `routine_runs`를 실패로 종결하고 1회성 예약의 `pause_reason`도 `failure`로 정정한다.

모델에서 Accept는 원래 예약 입력 수용, StartAnswerRetry는 같은 세션 1회 답 전용 재시도 진입, FinishAnswerRetry는 재시도 완료 또는 생성 실패 근거 확정, AbortRetryOnTool은 재시도 중 도구 호출 관측 시 즉시 중단하고 `tool_aborted_failure` 근거를 확정하는 전이, FailWithoutRetry는 한도·인증·안전 차단 등 비재시도 실패, Project는 `routine_runs` 정산, Render는 기존 게시 카드의 최종 상태 반영이다. RecoverOrDuplicate는 재시작이나 중복 관측에서도 새 입력 발사·2차 재시도·중복 실패 카드가 생기지 않는 동작을 추상화한다.

Safe는 입력 1회 이하(`inputs <= 1`), 답 전용 재시도 1회 이하(`retries <= 1`), 재시도 중 도구 호출이 관측되면 반드시 `tool_aborted_failure`로 기록되고 정상 종료(`normal`)로 정산되지 않음, 생성·비재시도 실패를 정상 종료로 정산하지 않음, 기존 실패 카드의 최종 상태 반영 1회 이하를 검사한다. Progress는 재시도 진입 뒤 종료 근거 확정, 실패 근거 저장 뒤 실패 정산, 카드가 있을 때 최종 표시 완료를 공정성 전제로 검사한다.

검사 결과: 이 수리 자리에는 `tla2tools.jar`가 없어 TLC 실행은 생략하고, 모델 상태 전이 전수 탐색(29개 고유 상태, 56개 전이, Safe 위반 0건, Progress 도달 확인)으로 정적 검증했다. Rust 시험과 실제 세 AI·Discord 확인은 PR CI 및 배포 검증에서 확인한다.

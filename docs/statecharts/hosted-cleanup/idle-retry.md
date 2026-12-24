# 유휴 종료 재시도

```mermaid
stateDiagram-v2
    [*] --> Candidate
    Candidate --> Recheck : 소유자와 행 확인
    Candidate --> Preserved : 최근 활동 또는 지원 불가
    Recheck --> Refused : 실행 증명 실패
    Refused --> Refused : 같은 증거로 기한 전 재방문
    Refused --> Recheck : 기한 도래
    Refused --> Candidate : 새 입력, 실행 교체, 증거 변경, 프로세스 종료
    Recheck --> Preserved : 점유 또는 재확인 실패
    Recheck --> Terminated : 종료와 행 퇴역 확인
    Preserved --> Candidate : 다음 스캔
    Terminated --> [*]
```

## 진입점

| 진입점 | 경로 |
|---|---|
| 5분 스캔 | src/server/maintenance_tick.rs:166,177 → src/services/dispatched_sessions/idle_candidates.rs:408,524 |
| 조회 전용 후보 API 및 전달받은 조회 | src/server/routes/dispatched_sessions.rs:158 → src/services/dispatched_sessions/idle_candidates.rs:78,166,66 |
| 정리 API 및 전달받은 정리 | src/server/routes/dispatched_sessions.rs:169 → src/services/dispatched_sessions/idle_candidates.rs:231,252,278 |
| 스캔과 API의 소유자 | src/services/dispatched_sessions/idle_candidates.rs:295 → src/services/discord/health/consumer_ports.rs:137,146 |
| 런타임 등록 및 미등록 | src/services/discord/herdr_terminate.rs:1417,1458,1474 → src/services/discord/herdr_terminate.rs:1126,1155 |

조회 API는 호스트 지원과 SQL 자격만 반환한다. 스캔과 정리 요청이 같은 소유자에게 도착한 뒤 실행 증명을 확인한다. 운영자 종료와 clear는 이 재시도 상태를 사용하지 않는다.

## 전이

| 전이 | 조건 및 코드 |
|---|---|
| 시작 또는 보존 → 후보 | src/services/dispatched_sessions/idle_candidates.rs:408,524 에서 재조회 |
| 후보 → 보존 또는 재확인 | src/services/session_host/idle_cleanup.rs:154,191 에서 동일한 자격, 한도, heartbeat 확인. 루틴이 만든 스레드는 1시간, 채널과 일반 스레드는 설정된 한도(기본 6시간). DB의 백그라운드 하위 행은 자격을 막지 않고, 실제 백그라운드는 재확인에서 대화 기록으로 판정 |
| 재확인 → 거부 | src/services/session_host/herdr_gate/hold_bound_capture.rs:140,149 에서 확인 도중 값이 바뀐 재확인 사유를 뺀 모든 실행 증명 거부를 저장. 증명 단계 전의 점유, 행 변경, 서버 확인 거부는 저장하지 않음 |
| 거부 → 거부 | src/services/session_host/herdr_gate/hold_bound_capture.rs:116,127,134 에서 행, 실행, 시각, 한도와 실행 표지, 문맥, 바인딩, 고정 기록, 기록 파일의 수정 시각과 크기가 같으면 기한을 늘리지 않고 보존. 기록 본문과 백그라운드는 다시 읽지 않으며 후보 상한에 세지 않음(src/services/dispatched_sessions/idle_candidates.rs:480) |
| 거부 → 재확인 | src/services/session_host/herdr_gate/hold_bound_capture.rs:120,152 에서 10분 뒤 재시도하고 같은 증거와 사유가 이어질 때 20분, 40분, 최대 60분 적용. 시간 경과만으로 풀리는 시간 미달도 이 기한에 다시 확인 |
| 거부 → 후보 | src/services/session_host/herdr_gate/hold_bound_capture.rs:120,127,134 에서 실행 교체, 입력, 증거 변경이나 종료 감지 시 현재 요청에서 평가. 소유자 재시작 시 메모리 상태 소멸 |
| 재확인 → 보존 | src/services/discord/herdr_terminate/idle_cleanup.rs:20,29,46 및 src/services/session_host/herdr_gate/hold_bound_capture.rs:149 에서 점유, 행 변경, 확인 도중 변경을 거부 |
| 재확인 → 종료 → 완료 | src/services/discord/herdr_terminate.rs:1155,1166,1173,1586 에서 이미 끝난 실행은 다시 닫지 않고 퇴역 전 재확인. 유휴 퇴역 성공 로그만 terminated |

## 환경과 실패 경로

| 의존성 | 기대 동작 | 시험 또는 실기 확인 절차 |
|---|---|---|
| 환경 변수 상속 | 설정과 실행 문맥 불일치 시 보존 | 격리 자식의 HERDR_CONFIG_PATH 및 실행 nonce 교체 확인 |
| 임시 디렉터리 | 마커, 바인딩, 기록 소실 시 종료 금지 | a_session_in_use_or_changed_during_the_check_is_never_expired |
| endpoint 부재 | 자격 또는 증명 거부 | 시험 인스턴스의 등록 endpoint를 제외하고 후보 API와 정리 API 대조 |
| CLI 링크 | 소켓 기반 판독을 유지하고 CLI로 강제 종료하지 않음 | 시험 인스턴스 PATH에서 Herdr CLI를 제외하고 소켓 판독 확인 |
| 프로세스 수명 | 이미 끝난 실행은 추가 close 없이 퇴역 | herdr_idle_six_hour_scan_retires_an_ended_pane_without_another_close_pg |
| 대상 외 턴과 호스트 | 활성 턴, tmux 마커 보존 | herdr_idle_six_hour_scan_rechecks_occupancy_before_disconnect_pg |
| 스레드 종류 | 루틴 스레드는 1시간, 일반 스레드는 채널과 같은 한도로 정리. 일반 스레드의 대화 이어받기 정보는 행 GC가 지우지 않음 | herdr_idle_scan_retires_routine_threads_after_one_hour_pg 및 herdr_idle_scan_retires_an_ordinary_thread_and_keeps_its_conversation_pg |
| 닫히지 않은 하위 행 | 완료 알림을 놓쳐 남은 행이 있어도 대화 기록상 비어 있으면 정리 | herdr_idle_scan_retires_a_session_with_background_rows_left_open_pg |
| 새 입력과 교체 | 같은 증거의 거부만 지연하고 교체된 실행은 즉시 판정 | idle_cleanup_defers_same_refusal_but_rechecks_replacement_pg |

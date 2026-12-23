# 물리 EOF 소비와 소스 순서

Refs #9123 S1. 구현 기준은 `d38351eb8e6f64451ef26e90251143669459ada8`이다. 이 모델은 기존 effort 종료 증거를 입력으로 삼는다. 공급자 종료 감지와 공지, 미봉인 본문 마감, 배포 E2E는 포함하지 않는다.

## 경계와 관찰값

- 채널, 공급자, 세션, 파일, binding seq와 nonce를 과거 로그에 대조한다. E는 저장된 cutoff다. L은 직전 검증된 E와 이번 prefix의 마지막 LF 다음 위치 중 큰 값이다. 같은 파일을 연 채로 `0..E`의 SHA-256과 `[L,E)`를 확인한다. 파일의 정체성과 fingerprint가 바뀌면 그 판독으로 인증하지 않는다. schema 1에 필드를 더하지 않는다.
- LF로 끝난 기존 기록은 그대로 처리한다. 저장 전 원시 증거를 받는 `append`와 `validated`는 LF 계약을 유지한다. 실제 종료를 관찰한 생산자는 열린 capture의 EOF와 prefix를 검증한다. 영속 증거를 읽은 소비자는 `validated_durable`과 writer의 공통 검증을 사용한다.
- 완성된 JSON은 기존 분류기가 읽는다. EOF에서 잘린 JSON은 검증된 바이트만 소비한다. 늦게 온 LF는 한 바이트다. 실제 closer는 읽기 직전 opener에 귀속하고 Closed 한 건을 낸다. 합성 종료는 정확히 일치하는 열린 창만 초기화한다.
- 스풀은 LF 단위로 전진한다. 실제 LF가 붙기 전에는 cursor가 L에 남아도 검증된 tail을 해당 소스 안에서 판정할 수 있다. LF가 붙은 뒤에는 같은 스풀 행 안의 증거 범위들을 분리한다. 게시 대상은 기존 소유권 판정이 결정한다. 재생 중 휘발성 fold 횟수는 부팅 때 초기화하고, Prepared와 Posted 및 Discord에서 발생한 논리적 효과는 유지한다.
- 모델은 동일 소스의 두 번의 cut, 최대 한 번의 crash, 후속 소스 한 개를 다룬다. E1과 E2의 opener와 실행을 각각 1과 2로 축약했다. `effects`와 `successorEffects`는 외부 효과 수다. 안정된 파일 바이트, 디렉터리 동기화, 올바른 history 판정과 약한 공정성을 가정한다. 네트워크가 영구히 응답하지 않을 때의 진척은 주장하지 않는다.

## 전이와 구현 좌표

모델 줄은 `WriterWake.tla` 기준이다.

| 전이 | 코드 좌표 | 검증 대상 |
|---|---|---|
| RestartInit 356 | `src/services/tui_o/store/spool.rs:406`, `src/services/tui_o/writer/replay.rs:17` | 시작 cursor, 기존 채무 |
| RestartPhysicalEnd 387 | `src/services/discord/commands/effort_restart/witness.rs:67`, `src/services/tui_o/writer/input_facts.rs:420`, `src/services/tui_o/store/restart_end.rs:287` | 이전 증거 적용과 EOF 저장 |
| RestartInstall 392 | `src/services/discord/turn_presence/activity/effort_restart.rs:55`, `src/services/tui_o/writer/restart_end.rs:29,231,535` | 과거 binding과 prefix 설치 |
| RestartReadOld 401 | `src/services/tui_o/store/restart_end.rs:212,243`, `src/services/tui_o/writer/input_facts.rs:476` | L과 E, 첫 opener |
| RestartGrow 406 | `src/services/tui_o/writer/input_facts.rs:304,476`, `src/services/tui_o/writer/restart_end.rs:434,508`, `src/services/discord/turn_presence/activity/effort_restart.rs:27` | 늦은 LF로 낡은 판정 갱신 |
| RestartBoundary 411 | `src/services/tui_o/shadow/capture.rs:274,385`, `src/services/tui_o/shadow/capture/observation.rs:54`, `src/services/tui_o/writer/input_facts.rs:320,703`, `src/services/tui_o/writer/restart_end.rs:314` | 실제 종료와 합성 종료 구분 |
| RestartSeparator 425 | `src/services/tui_o/shadow/capture.rs:453`, `src/services/tui_o/writer/rotation/retained_capture.rs:151` | 실제 LF와 뒤따르는 행 분리 |
| RestartReadNew 428 | `src/services/tui_o/writer/input_facts.rs:547,703`, `src/services/tui_o/writer/restart_end.rs:359` | 뒤 prompt의 opener |
| RestartSecondCut 436 | `src/services/discord/commands/effort_restart/witness.rs:67`, `src/services/tui_o/writer/input_facts.rs:420` | E1 이후 E2의 실행 귀속 |
| RestartSecondBoundary 441 | `src/services/tui_o/writer/restart_end.rs:231,314`, `src/services/tui_o/writer/input_facts.rs:320` | E2의 opener 일치 |
| RestartSeal 446 | `src/services/tui_o/writer/rotation/owe.rs:67`, `src/services/tui_o/writer/pieces.rs:239,274`, `src/services/tui_o/writer/deliver.rs:541` | owed 행의 기존 파생과 Prepared |
| RestartLateInstall 453 | `src/services/tui_o/writer/actor/publishing.rs:176,205`, `src/services/tui_o/writer/actor.rs:703` | 설치 지연을 가정한 반례 |
| RestartReplayOld 458 | `src/services/tui_o/writer/rotation/missing_park.rs:6`, `src/services/tui_o/writer/rotation/retained_capture.rs:203` | 흡수된 prompt도 재생 검증에 포함 |
| RestartSuccessor 463 | `src/services/tui_o/writer/rotation/claude_boundary.rs:279`, `src/services/tui_o/writer/rotation/retained_capture.rs:138,143` | 선행 소스 배출 후 후속 소스 진행 |
| RestartPost 470 | `src/services/tui_o/writer/deliver.rs:500,541` | Prepared 이후 요청과 불확실 응답 |
| RestartConfirm 479 | `src/services/tui_o/writer/deliver.rs:694`, `src/services/tui_o/writer/confirm.rs:132` | 미확정 요청 확인 |
| RestartHistoryUnavailable 486 | `src/services/tui_o/writer/confirm.rs:153`, `src/services/tui_o/writer/deliver.rs:766` | 읽을 수 없는 history |
| RestartRecordMissing 491 | `src/services/tui_o/writer/deliver.rs:762` | 부재 판정 기록 |
| RestartPrepareRetry 494 | `src/services/tui_o/writer/deliver.rs:500,541` | 기존 정책으로 재준비 가능한 경우 |
| RestartRecordPosted 498 | `src/services/tui_o/writer/deliver.rs:749,774` | 확인한 메시지 기록 |
| RestartCrash 503 | `src/services/tui_o/store/spool.rs:298`, `src/services/tui_o/writer/replay.rs:17` | 영속 채무 및 스풀 보전 |
| RestartBoot 514 | `src/services/tui_o/writer/actor/publishing.rs:176,205`, `src/services/tui_o/writer/rotation/readers.rs:51` | 설치와 정렬된 재생 |
| RestartRest 517 | `src/services/tui_o/writer/actor/publishing.rs:145` | 작업 없는 주기 |

## 판독 및 배출 진입점

| 진입점 | 호출 경로 |
|---|---|
| 생산자 | [T3 이전 tmux](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/commands/effort_restart/tmux.rs#L342) → `src/services/discord/commands/effort_restart/witness.rs:67` → `src/services/tui_o/writer/input_facts.rs:420` |
| 일반·관찰 reader | `src/services/discord/turn_presence/activity/effort_restart.rs:55` → `src/services/tui_o/writer/input_facts.rs:476,802` → `src/services/tui_o/shadow/capture.rs:385` 또는 `src/services/tui_o/shadow/capture/observation.rs:54` |
| live | `src/services/tui_o/writer/actor.rs:703` → `src/services/tui_o/writer/rotation/claude_boundary.rs:279` → `src/services/tui_o/writer/rotation/retained_capture.rs:7,138`. FD가 없는 기존 해제 분기도 32에서 먼저 처리 |
| 부팅·park 해제 | `src/services/tui_o/writer/actor/publishing.rs:205` → `src/services/tui_o/writer/rotation/replay_order.rs:21` → `src/services/tui_o/writer/rotation/readers.rs:143,166` → `src/services/tui_o/writer/rotation/missing_park.rs:6,31` |
| Claude 명시 재귀속·자동 판정 | `src/services/tui_o/writer/rotation/claude_boundary.rs:51,121` → `src/services/tui_o/writer/rotation/retained_capture.rs:271,306` |
| Codex fresh 판정 | `src/services/tui_o/writer/rotation/codex_fresh.rs:240` → `src/services/tui_o/writer/rotation/retained_capture.rs:271,306` |
| 공통 소유권 | `src/services/tui_o/writer/rotation/retained_capture.rs:151,173,203` → `src/services/tui_o/writer/rotation/owe.rs:67,135,192` → `src/services/tui_o/writer/pieces.rs:239,274` → `src/services/tui_o/store/ledger/input_notices.rs:165` |
| 중복 억제 | `src/services/tui_o/writer/replay.rs:17` → `src/services/tui_o/writer/deliver.rs:694` → `src/services/tui_o/writer/confirm.rs:132` |

자동 경계는 `src/services/tui_o/writer/restart_end.rs:446`에서 스풀 뒤에 연속한 인증 범위까지 부모의 완료점과 해시를 구한다. `src/services/tui_o/writer/fork_lineage.rs:169`에서 같은 열린 파일의 해시와 행을 함께 읽고 `src/services/tui_o/store/rotation.rs:394`에서 인계 시점의 부모와 대조한다. 역사 파일 부재 시 스풀 증명은 `src/services/tui_o/writer/restart_end.rs:70`, 재생 보류는 `src/services/tui_o/writer/rotation/retained_capture.rs:256`에서 처리한다.

전역 finish 참조는 제거했다. `scripts/check_tui_o_writer_census.py` (removed), `scripts/crate_split/partition.json`, `scripts/crate_split/tests/test_vistool.py`에 이 호출을 세는 항목이 없고 파일 제거와 게시 API 변경도 없다.

## 검증 결과

TLC 1.7.4로 `scripts/ci/statecharts_tlc.py`의 `parse_expected`와 `check_cfg`를 사용했다. `expected/tui-o-writer/WriterWake.tsv`의 25개 설정이 모두 일치했다. 아래 13개 외의 기존 WriterWake 설정 12개도 기대 집합이 일치했다. 반례는 모델의 Case로만 실행했다.

| WriterRestartEnd 설정 | 도달한 위반 규칙 |
|---|---|
| Fixed, Prefix, Native, Guarded | 없음 |
| Current, CurrentNonce | RestartExactEndEventuallyCloses |
| DropPrepared | RestartPreparedNotLost |
| Late | RestartNewPromptNotAbsorbed, RestartReplayVerified, RestartWitnessBeforeSeal |
| NewOpen | RestartOldEndCannotCloseNewOpen |
| Order | RestartSourceOrder |
| Repost | RestartReplyOnce |
| Unscoped | RestartExactEndOnly |
| WitnessLost | RestartWitnessBeforeSeal, RestartWitnessSurvivesBoot |

Order에서는 선행 범위 처리 전에 drain을 풀어 후속 POST가 먼저 발생한다. Late에서는 opener가 흡수된 뒤 설치가 도착해도 재생 판정을 거친다. Fixed에서는 두 cut 사이와 POST 직후에도 crash가 가능하다.

기존 `same_source_open_without_closer_progresses_after_exact_end`를 확장했다. 시험 범주는 ① 이슈 회귀, ② 전달 순서·중복 방지, ④ 증거 변조 거절이다. TLC는 ⑥에 해당한다. RED `d41e7b225601c4f5317ab7917f02cc7889aa242a`에서 공통 컴파일 성공, 선택 1건, 통과 0건, 실패 1건이었다. LF 없는 입력 11개에서 생산자가 `the transcript does not end on a complete record`로 거절했다. 이후 추가한 바닥 앞 opener 및 torn 연속 실행 대조는 이 RED 수에 포함하지 않았다.

GREEN `cb1150d0b89ab2c2aabb7f784fe50029f83e36b3`에서 GCP `rd-i9123-physical-eof-consumption-fx-rg2`의 `check --workspace --lib --tests`와 아래 네 단계가 모두 통과했다. 앞선 실행에서는 live 시험의 입력 공지 투영이 꺼져 있어서 답장 좌표가 비어 있었다. 모든 행에서 투영을 켜고 torn 연속 실행의 prompt에는 Discord 전달 형식을 사용했다. 순서와 좌표 단언은 유지했다.

| 시험 필터 | 선택 | 통과 | 실패 |
|---|---:|---:|---:|
| adk-discord `same_source_open_without_closer_progresses_after_exact_end` | 1 | 1 | 0 |
| adk-runtime `restart_end` | 7 | 7 | 0 |
| adk-discord `effort_restart`에서 단독 회귀 제외 | 8 | 8 | 0 |
| adk-discord `tmux_restart_handoff::`와 `o_recovery_cut_tests::` | 17 | 17 | 0 |

단독 회귀는 생산자와 두 reader의 소비 범위, live·부팅·경계 재판정의 게시 순서, 늦은 LF와 재부팅 후 게시 수, 실제 cursor와 공지 원점을 대조한다. `a_torn_eof_is_not_a_physical_turn_boundary`는 증거 없는 EOF 거절 대조다. 서버 재시작 경로는 `o_delegated_restart_handoff_keeps_only_the_marker`와 `o_delegated_recovery_body_posts_only_the_marker_without_evidence`로 확인했다. Herdr의 `effort_restart_resumes_the_ended_thread_while_an_older_cursor_drains`와 `effort_restart_launch_refuses_another_thread_before_any_pane`가 통과했다. 추가로 지정한 `restarted_herdr_channel_drains_only_an_admitted_bound_run_without_a_watcher_pg`는 루트 시험 호스트에 있어 adk-discord에서 선택되지 않았다. 실제 호스트 종료 및 배포 시험은 수행하지 않았다.


## 독립 리뷰 회귀 범위

기존 단독 시험의 표에 다음 조건을 추가했다. 위 GREEN 수치는 리뷰 전 결과다.

| 지적 | 표 입력 | 확인 대상 |
|---|---|---|
| P1-1, P1-2 | automatic, automatic_boot | LF 없는 부모의 실제 게시를 앵커로 삼아 Unknown 자식 승격, 부모 hash와 원래 cursor, 자식의 torn tail과 정지 여부 |
| P1-3 | archived | 스풀 cursor가 첫 LF 종료점을 지난 뒤 부모 파일을 옮기고 부팅해 두 소스의 순서와 게시 횟수 대조 |
| P1-4 | notice_chain | 같은 파일에서 Resume 이후 E2의 입력 공지가 두 번째 seq·nonce와 원본 범위를 유지하는지 대조 |
| P1-5 | stale | actor 확인 뒤 같은 inode의 tail을 변경·확장한 경우 이전 본문과 종료 적용 및 후속 소스 진행 보류 |

리뷰 수정 후 `862b0ff98aa888e061a4b7f3e2aee2de30063fce`에서 GCP `rd-i9123-physical-eof-consumption-fx-rv1`의 workspace check와 표적 시험 33건이 모두 통과했다. 위 표의 다섯 입력은 `same_source_open_without_closer_progresses_after_exact_end` 한 건에 포함했다. 나머지는 `restart_end` 7건, 중복 제외 `effort_restart` 8건, tmux 인계·서버 복구 17건이다. 별도로 지정한 부모 계보·회전·파일 부재 필터 4개는 adk-runtime에 등록돼 있어 이 실행의 adk-discord 결과에 포함되지 않았다.

`79bdfd4afee61054c86920d7f1d844307cac33db`에서 GCP `rd-i9123-physical-eof-consumption-fx-rv2`로 누락된 adk-runtime 시험 4건을 선택해 모두 통과했다. 두 실행 사이에는 이 보고서만 바뀌었다. 리뷰 수정 후 동일한 Rust 소스에서 중복 없이 총 37건을 실행했고 실패와 무시된 시험은 각각 0건이다.

| 추가 시험 | 확인 대상 |
|---|---|
| `every_byte_split_preserves_offsets_and_never_promotes_an_incomplete_tail` | 일반 partial의 위치와 미완성 행 제외 |
| `a_body_the_parent_only_announced_is_posted_from_the_resumed_source` | 부모가 예고만 한 본문의 재개 소스 게시 |
| `cleanup_retirement_keeps_health_and_notifications_clear_but_missing_undrained_halts` | 미소비 소스가 사라졌을 때 기존 정지 동작 |
| `readers_s1a_hourly_witness_survives_missing_restart_after_25h` | 재부팅 시 파일 부재와 기존 보관 증거 |

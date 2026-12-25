# 검증 바인딩 없는 Claude 스레드 cold resume 상태 차트 — #8372
<!-- doc-path-refs: removed src/services/discord/turn_bridge/completion_postlude.rs src/services/discord/turn_bridge/completion_postlude/channel_writeback.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/retry_state/replay.rs src/services/discord/turn_bridge/terminal_outcome_delivery/recovery_retry.rs -->

코드 기준: **main `4c3ff0b0b7` + 구현 커밋 `44be986d8e`·`c36873023a`·`42f266b870`·`e0b07d09a1`·`90e11f9713`**(`wt/i8372`). `ThreadIngress.tla`에 `ResumeSpec` 하위 명세를 붙였다. 기존 `Spec`·`HerdrSpec`에는 `UNCHANGED rvars`만 더했고 새 CONSTANT는 없다. 모델 GREEN은 구현·운영 수용 완료가 아니다.

범위: 예약 정책 아래에 있는 late-adopt Claude 스레드 child(`claude_thread.rs` `launch_policy`: Deferred 또는 parked) 하나와 사람 입력 2건. adoption이 Committed로 넘어간 child는 예약 대상이 아니라 이 투영 밖이다. 답 게시·세션 저장·훅 검증 기록은 `RAnswer` 한 전이로 묶여 있어, 재시작 중 중복 게시 부재까지는 이 모델이 보이지 않는다.

## 진입점과 모델 값

| 모델 값·행동 | 코드 근거 | 뜻 |
|---|---|---|
| `InitialSession="unboundStored"` (`rstored=process`, `rbinding=none`) | 루틴 process 실행이 스레드 세션 행을 자기 세션으로 바꿈: `completion_postlude.rs` → `channel_writeback.rs` `persist_provider_session` | 헤드리스 루틴 결과 스레드(E1) |
| `InitialSession="boundStored"` (`tui`/`hook`) | TUI pane 훅이 남긴 검증 기록: `claude_fold.rs` `verified_claude_sources` | 사람·Tmux 루틴 스레드(E4) |
| `InitialSession="noneStored"` | 새 스레드 첫 입력, `/clear` 뒤 | 저장 세션 없음(E6) |
| `RLaunch` → `RRefuse` | `tui_session_launch.rs` `reserve(.., ResumePane::Cold)` → `claude_fold.rs` `reserve_thread_resume` "has no verified binding" → 원문 보관 알림 | 현재 코드의 거절 |
| `RLaunch` → `RFresh` (`RFix="fresh"`) | `unverified_thread_resume.rs` `apply`(intake `session_preparation.rs` `restore` 끝, `headless_turn.rs` 복원 블록 뒤) → `claude_thread.rs` `cold_resume_unverified`. 호스트가 tmux로 읽힐 때만(`turn_host.rs` `for_observation`) | 수리: 세션을 비우고 fresh 시작, `rnotice="fresh"` 알림 1회 |
| `rprompt="withRecent"` / `"withRecentAndPrevious"` | `channel_recent_context.rs` `load_channel_recent_context` | 일반 fresh는 최근 쌍, 미검증 세션을 대체한 fresh는 직전 세션 참조도 포함 |
| `RWarm` | `claude.rs` `resolve_live_claude_tui_session`의 live pane 경로. 판정은 pane이 없다고 관측될 때만 참(`probe_tmux_session_pane_liveness`) | 살아 있는 pane 입력은 바뀌지 않음 |
| `RRoutineNext` | 다음 루틴 process 실행이 세션 행을 다시 바꿈 | 예약 대상 child에서만 다시 fresh |
| `RRestart` → `uncertain` → `RShowFailure` | 재시작 때 제출된 입력은 재전송 없이 실패 알림으로 끝남 | 보이는 실패 |
| `RClear`, `RIdleReap` | `/clear`, idle 회수 | 인접 경로 |

## 규칙

- INVARIANT `RNoSilentLoss`: 보관이면 다시 보내라는 알림이 있다.
- INVARIANT `RNoSilentFailure`: 실패로 끝난 입력에는 사람에게 보이는 실패 알림이 있다(`rshown`).
- INVARIANT `RAnswerOnce`: 입력당 답 게시 ≤1, 답 게시 ⇔ 1.
- INVARIANT `RVerifiedResumeKept`: 검증 바인딩이 있으면 fresh로 바꾸지 않는다.
- INVARIANT `RVerifiedMeansObserved`: 검증 기록은 훅 관측만 만든다.
- INVARIANT `RFreshCarriesRecent`: 저장 세션을 대체한 fresh 시작(`rnotice="fresh"`)의 첫 프롬프트는 `withRecentAndPrevious`다. 제출과 재시작 후 결과 미확정 동안 `rprevious`가 대체한 세션을 가리킨다.
- PROPERTY `RPersonServed`: 보관 대기 입력은 결국 답 게시 또는 알림이 보인 실패로 끝난다. "다시 보내 주세요" 보관은 끝으로 치지 않는다.

## #8452: 프롬프트 조립 전 resume 실패

코드·모델 기준 `0c437dcbb102b152ea4c6201803b3d9119edfef2`. 이 투영에서 `rprevious`는 일반적인 세션 저장값이 아니라 아직 소비되지 않은 `ResumeFailed`의 직전 ID다. 자동 retry는 같은 저장·조회 경계를 쓰지만 사람의 스레드 입력을 다루는 `ResumeSpec` 밖이므로 DB 회귀 시험으로 구별한다.

| 전이·진입점 | 코드 좌표 | 결과 |
|---|---|---|
| `RLaunch` → `RFresh` | `intake_turn/session_preparation.rs:91`, `headless_turn.rs:673` → `unverified_thread_resume.rs:65-76` → `previous_provider_session.rs:55-89` | 교체할 native ID를 버리기 전에 기록한다. 검증된 resume과 살아 있는 pane은 대체하지 않는다. |
| 공유 세션 자동 retry | `turn_bridge/retry_state/replay.rs:26`, `terminal_outcome_delivery/recovery_retry.rs:64` → `retry_state.rs:184-235` → `previous_provider_session.rs:24-53` | 호스트가 허용한 공유 세션만 초기화 전에 기록한다. 격리 루틴, ExactRetry, Hold는 이 경계를 만들지 않는다. |
| `RRestart`, `RShowFailure` | `src/db/session_transcripts/channel_clear_boundary.rs:35-45,48-95,99-139` | 세대가 같고 이후 채널 문맥용 transcript가 없으면 재접속 뒤에도 JSONB가 pending이다. 증거 전용 행은 소비하지 않는다. |
| 첫 프롬프트 | `intake_turn.rs:889`, `headless_turn.rs:703` → `prompt_builder/channel_recent_context.rs:57-110` → `turn_context.rs:19-33`, `input_payload.rs:13-20` | 일반 fresh는 최근 쌍과 참조, retry는 참조만 싣는다. `prompt_builder/manifest.rs:117-140`에서 경로와 ID가 미리보기에 들어가지 않는다. |
| `RAnswer` | `turn_finalizer/native_completion.rs:347-365` → `src/db/session_transcripts.rs:344-395` | 메시지 시작 시각은 경계 생성보다 이르므로 resume 실패는 실제 clear 시각을 앞당기거나 갱신하지 않는다. 새 ID의 첫 문맥 행이 커밋되면 조회에서 pending이 사라진다. |
| `RClear`, `RRoutineNext` | `commands/control/clear_teardown.rs:45-49`, `src/db/session_transcripts/channel_clear_boundary.rs:35-45,73-86` | 새 clear 경계가 대체하거나 다음 채널 문맥 기록이 소비한다. 실물 clear의 시각 차단은 유지한다. |

`ThreadResumeFresh.cfg`에서 이전 동작(최근 쌍만 주입), 재시작 시 ID 삭제, 답 커밋 후 ID 잔존을 각각 넣으면 `RFreshCarriesRecent` 위반(각각 6·14·13개 distinct 상태에서 중지). 수정 모델은 299개 distinct 상태에서 위반 0. TLC 1.7.4로 `ThreadIngress`에 연결된 19개 cfg만 검사해 기대 반례 포함 19/19 일치, 미완료 0. 이는 Rust 실행 결과가 아니다.

## #8372 당시 결과 (TLC 1.7.4, statechart 도구)

| cfg | distinct 상태 | 결과 |
|---|---:|---|
| ThreadResumeBefore (현재 코드, E1) | 191 | **RED** `RPersonServed` |
| ThreadResumeFresh (수리, E1) | 297 | GREEN |
| ThreadResumeBoundRoutineBefore (현재, E5) | 275 | RED `RPersonServed` |
| ThreadResumeBoundFresh (수리, E5) | 330 | GREEN |
| ThreadResumeBoundNoRunCurrent / Fresh (E4) | 120 / 120 | GREEN / GREEN |
| ThreadResumeNoneFresh (E6·`/clear`) | 208 | GREEN |
| ThreadResumeRecord (버린 안 b) | 초기 상태 | RED `RVerifiedMeansObserved` |
| ThreadResumeRecordLegacy (안 b, 배포 전 스레드) | 267 | RED `RVerifiedMeansObserved`, `RPersonServed` |
| ThreadResumeRecordLegacyLive | 267 | RED `RPersonServed` |
| ThreadResumeFreshAll (변이: 검증 바인딩이 있어도 fresh) | 6 | RED `RVerifiedResumeKept` |
| ThreadResumeFreshLate (변이: launch 층에서만 fresh) | 6 | RED `RFreshCarriesRecent` |
| ThreadResumeFreshNoRecent (변이: 최근 대화 주입 제거) | 6 | RED `RFreshCarriesRecent` |
| ThreadResumeSilentFail (변이: 거절이 알림 없이 실패로 끝냄) | 191 | RED `RNoSilentFailure`, `RPersonServed` |
| ThreadResumeFreshSilentRestart (변이: 재시작 실패 알림 없음) | 297 | RED `RNoSilentFailure`, `RPersonServed` |

차트: [현재 코드](thread-resume-before.chart.mmd), [수리](thread-resume-fresh.chart.mmd). view: `thread-resume.view.mjs`.

## 반례와 코드 대조

`ThreadResumeBefore`의 `RPersonServed` 반례(9걸음): process/none 저장 → 재시작·루틴 재실행 → 입력1 보관 대기 → cold 실행 → **원문 보관(다시 보내라는 알림)** → `/clear` → 입력2만 fresh로 답 → 입력1은 끝까지 보관. 코드에서 같은 전이는 `tui_session_launch.rs`의 cold 예약 → `claude_fold.rs`의 "has no verified binding" → `start_failure.rs`의 owner_start_failed → `retained_notice.rs`의 보관 알림이고, 운영 로그의 스레드 `1690944400000000000` 입력 세 건과 같다. 출구가 `/clear`뿐인 것은 `session_preparation.rs`의 cleared 분기와 `tui_session_launch.rs`의 `if resume && …`로 확인했다.

새 변이 두 개의 반례: `ThreadResumeSilentFail`은 입력1이 cold 실행에서 알림 없이 `failed`가 되는 3걸음, `ThreadResumeFreshNoRecent`는 입력1의 fresh 시작이 `rprompt="none"`인 채 `rnotice="fresh"`가 되는 3걸음이다. 두 규칙을 넣기 전 모델은 이 변이를 GREEN으로 통과시켰다.

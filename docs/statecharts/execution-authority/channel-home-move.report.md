# 채널 실행 노드를 바꾼 뒤 첫 메시지 (#9307, #8486)

초기 모델의 기준은 `31658ab9369708197ce6f0cfa0d90ff681abce33`이다. [상태도](channel-home-move.chart.mmd)는
[ChannelHomeMove](ChannelHomeMove.tla)의 정상 설정을 그린다. [ExecutionAuthority](ExecutionAuthority.tla)의
한 채널, permit, gate, install, admission, 첫 게시를 두 실행 노드에 걸쳐 추적한다.
설정 저장 성공, 실행 권한 인수, Discord 본문 게시를 구분한다.

## 미시작 입력과 되돌리기 (#11394)

워커가 가져간 글도 접수 기록이 미시작이면 같은 글을 옮길 수 있다. `held`와
`spawned` 모두 옛 권한을 회수한 뒤 현재 세션에 연결한다. `Start`는 새 소유자와
세션이 일치할 때 한 번 열린다. 시작 뒤에는 게시까지 이동할 수 없다.
`owner_record/input_start.rs`와 `commands/node/movement.rs`가 같은 채널 잠금으로
시작과 이동을 직렬화한다. Codex 채널 이동과 스레드 복귀를 추가했다. 변경 후 기본 cfg의 TLC 결과는
생성 258개, 서로 다른 상태 204개, 대기 0개, `STEP_RC=0`이다.

## 같은 입력에서의 반례와 정상 경로

Claude 채널에 `worker`, 에이전트에 `gateway`를 지정한다. gateway 세대 0의 세션이
남아 있을 때 메시지 하나가 온다. 두 경로의 차이는 `Retire`가 옛 실행 권한을 닫는지뿐이다.

| 전이 | 차단 생략 `FenceOld = FALSE` | [기본 cfg](ChannelHomeMove.cfg) `TRUE` |
|---|---|---|
| `Resolve → NextMessage` | 채널 우선, 입력 보류 | 동일 |
| `Retire` | gateway gate가 owned로 남음 | gateway gate가 closed |
| `Transfer → Install` | worker 세대 1, 새 nonce | 동일 |
| `Start` | 현재 세대에서 실행 시작 | 동일 |
| `FirstPost` | gateway가 먼저 쓰면 `NoOldReply` 위반 | worker만 쓸 수 있음 |
| 늦은 `FirstPost` | worker가 먼저 쓴 뒤 gateway가 쓰면 서로 다른 답 2개로 `OneReply` 위반 | 남은 게시자 0, 답 1개, 거절 0개 |

이 표는 전이식을 손으로 대조한 결과다. 차단 생략은 옛 노드의 게시 권한까지 남긴
가정이다. 실제 `owner_record/output.rs:102–116`은 게시 전에 활성 세대와 binding을
재검사한다. 이 반례로 현재 제품의 중복 게시를 주장할 수 없다.

기본 설정의 전이식을 10개 입력 × 3개 호스트로 나누면 이동 18개, 제자리 6개,
부팅 거부 6개다. 이동 시 `Retire` 뒤 `Old`가 게시자에서 빠지고 `Transfer`가 세대를 올린다.
gateway로 돌아올 때에는 기존 worker 세대 1과 gateway에 남은 세대 0의 세션을 각각
`Install` 후보로 둔다. 둘 다 새 gateway 세대 2와 다르므로 새 nonce가 필요하다.
제자리에서는 기존 세션과 현재 세션이 같아 게시자가 하나다. 두 경우 모두
`Writers`가 비지 않아 `Refuse`는 열리지 않는다. 입력은 하나이고 게시자별로
한 번만 게시한다고 가정한다. 동일 게시자의 전송 재시도 중복은 범위 밖이다.

`TypeOK`는 provider와 실제 채널 ID를 보존한다. `HomePolicy`는 각 입력에 따로 적은
설정 출처와 목적지, agy 차단 여부를 비교한다. `NoForeignPermitHost`는 허용 시점부터
세대와 세션을 확인한다. `OneReply`와 `NoOldReply`는 첫 답 뒤에도 적용된다.
진행 전이에는 순환이 없다. `WF_vars(Advance)` 아래 `FirstAnswer`는 유효한 입력마다
현재 세션의 답까지 도달하도록 요구한다. 비선호 agy는 부팅 검증에서 끝나며
이때 메시지를 받지 않는다. 이 설정 오류는 수신 메시지의 거절 횟수에 포함하지 않는다.

## 코드 대조와 기존 시험

아래 경로는 `src/services/` 기준이다. 시험의 단언을 읽었으며 Rust 시험은 재실행하지 않았다.

| 경계 | 근거와 확인 범위 |
|---|---|
| 설정 | `tui_o/channel_policy.rs:193–203,866–918` 채널 → 에이전트 → 선호 gateway. 클러스터 활성, 선호 gateway와 로컬 ID가 있는 입력이다. `o_home_routes_channel_before_agent_then_gateway`, `o_home_change_rejects_nonpreferred_agy_at_boot` |
| 저장 | `discord/commands/node.rs:82–114` 부모 설정 조회와 트랜잭션 커밋 후 재조회. 충돌은 미확정이다. `node_pg_commit_readback_reset_and_late_seed_without_owner_pg`, `a_thread_shows_the_node_it_inherits_from_its_parent_pg`. 모델은 설정이 확정된 시점에서 시작한다. |
| 대기와 인수 | `cluster/intake_router_hook/owner_record/custody.rs:186–257` 보류와 이전 실행 정리, `owner_record.rs:219–255` 기존 소유자와 세대를 확인하고 다음 세대를 설치한다. `o_home_change_adopts_idle_gateway_session_pg`, `o_home_change_moves_active_worker_pg`, `o_home_change_removal_fences_worker_before_gateway_return_pg`의 공통 `finish_switch`는 Ended를 제공하고 superseded → active와 admitted까지 확인한다. |
| 권한과 세션 | `tui_o/channel_policy.rs:766–786,818–827` 변경 시 닫기와 일시 중지 구분. `tui_o/ownership/execution.rs:44–79,394–440` 동일 실행과 최초 연결의 세대 조건, 저장된 호스트와 nonce 검증. `dispatched_sessions.rs:158–170`과 `tui_o/channel_policy.rs:551–565`의 selector 차단은 노드 차이를 본다. `o_home_move_starts_fresh_instead_of_resuming_the_previous_node_pg`는 Codex의 옛 ID 숨김까지 확인한다. 같은 노드의 과거 세대 배제와 첫 답은 이 시험으로 입증되지 않는다. |
| 스레드 | `tui_o/cutover/intake_route.rs:71–106` 부모는 설정에만 사용한다. 권한에는 자식 ID, 실행자, 세대가 맞아야 한다. `o_home_routes_channel_before_agent_then_gateway`의 41 → 44 상속과 대조했다. |
| 호스트 | `src/domain/host_observation.rs:1–36`의 herdr, herdr_core(hc), rex를 같은 binding 규칙에 넣었다. 한 이동에서 호스트 종류는 고정한다. `retired_host_cannot_be_adopted_from_a_stored_native_receipt`는 tmux와 process를 제외한다. |

## 검증 범위

| 대상 | 시나리오 | 기대 결과 | 이 레그의 근거 |
|---|---|---|---|
| Claude | gateway→worker | 새 세션의 첫 답 1개, 거절 0개 | 전이 대조와 인수 시험 소스 |
| Codex | 설정 없음 | 기존 gateway와 세션 유지 | 기본값 및 selector 시험 소스 |
| agy | 비선호 home | agy와 antigravity 설정 차단 | 부팅 검증과 시험 소스 |
| 스레드 | 부모 상속 후 이동 | 옛 세대 응답 0개, 자식 ID 유지 | 부모 정책과 permit 검사 대조 |

새 검증은 범주 ⑥ TLC 한 모델이다. 기대 결과는
`docs/statecharts/expected/execution-authority/ChannelHomeMove.tsv`에 모든 규칙 통과로 등록했다.
`scripts/ci/statecharts_tlc.py`로 이 cfg만 골라 실행해 통과했다(`STEP_RC=0`, 초기 모델에서 서로 다른 상태 120개).
아래 재현에서 `red.cfg`는 `NoOldReply`, `duplicate.cfg`는 `OneReply` 위반으로 끝났다(종료 12).

재현은 `docs/statecharts/execution-authority`에서 이 모델만 대상으로 한다.
첫 위반에서 멈추는 TLC의 특성상 두 답은 `OneReply`만 남겨 따로 관찰한다.
정상 검사는 원본 cfg의 모든 규칙과 시간 속성을 사용한다.

```sh
unset TMUX TMUX_PANE
set -eu
work=$(mktemp -d)
cp ChannelHomeMove.tla ChannelHomeMove.cfg "$work/"
cd "$work"
sed 's/FenceOld = TRUE/FenceOld = FALSE/' ChannelHomeMove.cfg > red.cfg
sed '/^INVARIANT /{ /OneReply/!d; }; /^PROPERTY /d' red.cfg > duplicate.cfg
tlc_home_move() {
    java -XX:+UseSerialGC -cp "$HOME/.local/share/tla2tools/tla2tools-1.7.4.jar" tlc2.TLC -workers 1 -config "$1" ChannelHomeMove
}
for pair in red:NoOldReply duplicate:OneReply; do
    name=${pair%:*}
    rc=0
    tlc_home_move "$name.cfg" > "$name.log" 2>&1 || rc=$?
    test "$rc" -eq 12
    grep -F "Invariant ${pair#*:} is violated" "$name.log"
done
tlc_home_move ChannelHomeMove.cfg
```

상시 E2E의 agy ACP 경로는 `scripts/e2e/continuous/plan.py:11–12`의 E-66이다.
두 노드 전환은 위 PG 시험과 대조했다. 직접 입력 비추기의 E-4는
`tests/e2e/tui_relay/scenarios/retired/`에 있어 상시 통과로 세지 않았다.
Windows, 직접 입력 반영, `/model`과 TUI 유지, 각 호스트의 실기, agy ACP 및 실제 두 노드의 첫 답은
모두 미검증이다. DEV_VERIFY, fake_e2e, Discord 전송을 실행하지 않았다.

| 환경·실패 경로 | 기대 동작과 확인 수단 |
|---|---|
| 환경 변수 상속 | 선호 노드와 로컬 ID가 확정된 경우만 모델링한다. 실제 환경 로딩은 미검증이다. `explicit_home_without_a_gateway_does_not_admit_an_unknown_destination`는 미상 목적지를 다룬다. |
| 임시 디렉터리 | 재현용 cfg는 격리하고 원본을 보존한다. 생성 실패 시 위 명령은 중단된다. 테스트 런타임 격리는 `o_home_move_starts_fresh_instead_of_resuming_the_previous_node_pg`에서 확인한다. |
| endpoint 부재 | 저장 결과를 확인할 수 없으면 인수 성공으로 보지 않는다. `node_pg_borrowed_owner_transaction_rolls_back_and_read_failure_is_not_local_pg`는 읽기 실패를 다룬다. 실제 통신 단절은 미검증이다. |
| CLI 링크 | 실행 파일 부재나 시작 실패는 정상 진행 가정 밖이다. 실행 실패 시 첫 답 성공으로 집계하지 않는다. 실기 미검증이다. |
| 프로세스 수명 | 정상 종료 뒤 인수를 가정한다. `finish_switch`의 Ended 응답과 대조했다. 강제 종료·연락 두절·지연 정리는 범위 밖이다. |
| 다른 턴 | `/model`, 직접 터미널 입력, 제어 명령과 인수 안내는 본문 답 수에 넣지 않는다. `model_catalog_observation_reaches_actual_model_picker`는 선택기까지 다룬다. 이동 중 실기는 미검증이다. |

## 크기와 잔여 경로

```text
LEAN_PROD_NET=+0
LEAN_SMALLER=기존 ExecutionAuthority 보고서에 전이 표만 추가하면 전용 반례 재현과 진행 검사가 빠진다.
```

계획 순감 0줄, LEAN_CAP=0. 시작 시 여섯 파일과 전용 기대값 장부가 없었다.
제품·기존 시험·주기·대기 시간 변경은 없다. 옛 실행 경로의 제품 삭제나 복원도 없다.
기존 세션 조회와 인수 경로는 그대로 남는다. 새 Rust 시험과 부모 모듈 변경은 없다.

끝 확인에서 `origin/main`은 `55dc64eaa6`으로 전진했다. 차이는 대시보드 세 파일이고
위 코드 좌표는 그대로다. 병합 뒤 `python3 ~/skills/agentdesk-issue-pipeline/scripts/pr_cap_prod.py origin/main HEAD`로
측정한 제품 코드는 0파일, 추가 0줄, 삭제 0줄, 실제 순감 0줄이다. 상한 +5000과
LEAN_CAP=0을 충족했다. Rust 포맷 대상은 없었고 `module_layer_gate.py`와
`Giant script line caps (#9110)`가 통과했다.

## 자체 점검

- 모델의 시작 상태만 지정했다. 운영 상태나 원장을 직접 바꾸지 않았다.
- 전이별 근거와 기존 시험 이름을 위에 적었다. TLC는 통과했고 실기 성공은 미확인이다.
- Herdr·hc·rex와 스레드는 모델에 포함했다. tmux는 저장된 실행의 재채택 거부 시험과 대조했다.

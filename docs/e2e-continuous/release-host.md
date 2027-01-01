# 릴리스 호스트 프로필: 기존 계정으로 도는 상시 E2E

배포 뒤 스모크(E-50·E-51)와 같은 서버·같은 시험 채널·같은 로그인 계정을 쓴다. 시험용 토큰을 따로 공급하지 않는다.
서버 설정 파일은 읽지 않는다. `/api/health/detail`에서 head·boot와 hc 연결 상태를 확인하고, 대상 채널의 `tui_o_writer_readiness` 행에서 `/terminal` 선택을 반영한 엔진과 실행 노드를 확인한다.

Claude·Codex 행의 `mode`는 이 컴퓨터가 아는 현재 방식(`stream` 공식 통신, `tui` 터미널)이고, `mode_reason`은 그 방식을 정한 이유다. `switching`은 전환의 **목적지**, `running`은 도는 실행, `kept_screen`은 미완료 전환에서 보존한 화면이다. `project`는 프로젝트 실행, `other_provider`는 다른 AI 선택, `channel_choice`는 채널 자체 선택이다. 부모에서 온 값은 `parent_switching`·`parent_choice`, 기본값은 `default`(설정이 터미널을 요구하면 `terminal_setting`)다. `next_mode`·`next_mode_reason`은 같은 선택 기록에서 실행과 미완료 전환을 빼고 판정한 값이지, 처음 그 방식으로 켰던 이유나 전환 완료를 확인한 값이 아니다. 판정할 수 없는 값은 `null`·`unknown`이다. `accepts`는 방식이 아니라 입력 가능 여부다.

모든 컴퓨터에서 같은 배포판의 상세 조회와 `/api/agents`를 읽는다. 등록된 Claude·Codex 채널을 기준으로 (AI, 채널 번호)를 한 번만 세고, 등록 목록 밖의 행(과거 스레드 등)은 따로 둔다. 다른 컴퓨터의 실행은 추정하지 않는다. 상세 행이 없거나 방식이 미상이거나 컴퓨터마다 방식이 다르면 미상으로 남긴다. AI별 공식 통신·터미널·미상의 합이 등록 수와 맞는지 확인하고 터미널은 현재 이유와 다음 방식·이유도 적는다. 응답을 못 읽은 컴퓨터가 있으면 전체 집계로 보지 않는다.

## 구성

| 조각 | 하는 일 |
| --- | --- |
| `scripts/e2e/continuous/release_host.py tick` | launchd가 5분마다 깨운다. off면 서버를 관측하지 않고, 아직 켜짐으로 보이는 status만 꺼짐으로 바꾼다. on이면 서버 identity를 관측하고, 핵심 묶음 주기 요청을 넣은 뒤 runner tick을 한 번 돈다 |
| `scripts/e2e/continuous/smoke_driver.py` | runner가 부르는 driver. 스모크와 같은 preflight·판정을 쓰고, 하네스를 자기 프로세스 안에서 돌린 뒤 schema2 보고를 낸다 |
| `scripts/e2e/continuous/turn_gate.py` | 하네스의 모든 입력 직전에 불린다. 앞 턴을 실제 사용량으로 정산한 뒤에만 다음 턴을 예약한다 |
| `scripts/e2e/continuous/usage.py` | 시험 셀 세션의 전사에서 한 턴이 덧붙인 바이트만 읽어 토큰을 센다. 입력과 끝난 응답의 사용량이 모두 있어야 값이 된다 |
| `scripts/e2e/continuous/after_deploy.sh` | `deploy-release.sh`가 스모크 뒤에 부른다. 배포 SHA 요청을 inbox에 넣고 tick job을 올린다. 전체가 20초 안에 끝나지 않으면 그 단계를 끊고 배포를 계속한다 |
| `scripts/launchd/com.agentdesk.e2e-continuous.plist` | tick job 틀. 실행 주기가 아니라 깨우는 주기다 |

기기 전용 설정은 `~/.adk/e2e-continuous/config.json`(0600, 디렉터리 0700)이고 상태는 그 옆 `state/`다.
이 파일이 없으면 배포 스크립트의 호출은 아무 일도 하지 않는다. 끄기는 이 파일의 `enabled=false` 한 곳이다.
끄면 다음 tick(또는 다음 배포)이 `status.json`을 꺼짐으로 바꿔 소비자가 `DISABLED`·`enabled=0`을 본다.
tick job은 그대로 둔다. 끌 때 돌던 실행이 끝나며 켜짐으로 다시 쓰면 그다음 tick이 바로잡는다.
한 번도 켠 적이 없어 status가 없는 기기에는 아무것도 쓰지 않는다.
채널 ID·bot ID·경로만 담고 비밀값은 담지 않는다.

```json
{"enabled": true, "core_interval_s": 43200, "tick_interval_s": 300, "max_run_s": 600, "tick_grace_s": 300,
 "state_dir": "<home>/.adk/e2e-continuous/state",
 "resource": {"guild": "<id>", "parents": ["<claude 채널>", "<codex 채널>"], "bot_set": ["<bot id>"]},
 "driver": ["/usr/bin/env", "python3", "-m", "scripts.e2e.continuous.smoke_driver", "--config", "<이 파일>"],
 "capabilities": ["usage:claude", "turn_budget:claude", "usage:codex", "turn_budget:codex"],
 "reservation": {"P": {"claude": {"turns": 4, "tokens": 400000, "time_s": 150}}},
 "budget": {"claude": {"daily_turns": 36, "daily_tokens": 2880000, "daily_time_s": 1800}},
 "occurrence_contracts": {"E-50": {"busy_basis": null, "placement": null, "operation": "clear_and_turns", "occurrence": 1}},
 "required_assertions": {"E-50": ["turns_delivered_once"]},
 "release_host": {"base_url": "http://127.0.0.1:8791", "binary": "<release>/bin/agentdesk",
                  "runtime_root": "<release>/runtime",
                  "deploy_lock": "<release>/runtime/deploy-release.lock",
                  "cells": {"claude-hc": {"channel_id": "<id>", "deadline_s": 120, "turn_tokens": 100000},
                            "codex-hc": {"channel_id": "<id>", "deadline_s": 150, "turn_tokens": 40000}}}}
```

`cells`에 없는 칸은 켜지 않은 칸이다. driver는 입력을 보내지 않고 `UNEVALUABLE`/`CELL_NOT_ENABLED`를 낸다.
칸 이름은 manifest의 칸이다. `usage_wait_s`(기본 20)는 한 턴의 사용량 기록을 기다리는 한도다.

기존 배포 확인 설정의 `release_host.cells` 키를 `claude-hc`와 `codex-hc`로 바꾸고 채널 ID는 그대로 둔다.

## 주기

배포 확인 설정의 `rotation_interval_s`는 null이거나 없어야 한다. 값을 넣으면 runner가 설정 오류로 거절한다. agy 하루 확인만 이 값을 쓴다.
회전 묶음과 하루 전체 묶음은 지웠다. 기기 설정에 남은 `daily_full_at`은 읽지 않는다.
`core_interval_s`는 핵심 묶음 P를 다시 돌리는 주기다. supervisor는 현재 배포 head의 P 결과가 이 주기보다
오래됐거나 없을 때 `core-<head 12자>-<주기 칸>` 요청 하나를 inbox에 넣는다. 같은 head·같은 칸은 요청 ID가 같아
한 번만 돈다. 그 head의 배포 요청이 이미 기다리고 있으면 넣지 않는다. status의 `rotation_interval_s`에는
핵심 묶음 주기(agy 상태 파일이면 23시간)를 실어, 소비자가 `주기 + max_run_s + tick_grace_s`로 결과 만료를 판정한다.

배포 lock이 잡혀 있으면 배포 스모크가 같은 셀을 쓰는 중일 수 있으므로 실행하지 않고 heartbeat만 갱신한다(`DEFERRED_DEPLOY`).
배포 중이 아닌데 서버를 관측할 수 없으면 실행도 heartbeat도 하지 않는다(`HOST_UNAVAILABLE`). tick 두 번 뒤 소비자가
`HEARTBEAT_STALE`로 보여 주므로, 죽은 서버 위에 옛 결과가 그대로 남지 않는다.

## driver 계약

- 채널 lease를 상속받지 못했거나, 켜지 않은 칸이거나, 셀이 idle이 아니면 입력 없이 거절한다(턴 0, 토큰 0).
- P는 입력 전과 실행 뒤 대상 채널에 배정된 로컬 hc endpoint의 연결을 확인한다. 배정이나 연결을 확인할 수 없으면 입력 전에 `HOST_MISMATCH`로 거절한다.
  preflight는 대상 writer, mailbox, 큐와 `/api/sessions`의 소유권과 활동을 확인한다.
  각 턴의 본문이 한 번 도착하고 첫 두 턴의 native 세션 ID가 같으며 비운 뒤 바뀌어야 통과한다.
- **하네스는 driver 프로세스 안에서 돈다.** 채널 lease를 가진 프로세스가 곧 입력을 보내는 프로세스다. driver가 죽으면
  입력도 같이 끝나고, lease가 풀린 뒤 남아서 보내는 프로세스가 없다.
- **턴마다 예산을 확인한다.** 하네스의 모든 채널 입력은 보내기 직전에 gate를 지난다(`tui_relay/discord.py`의 `input_gate`).
  gate는 앞 턴을 실제 사용량으로 정산한 뒤에만 `TurnGuard.start(turn_tokens)`로 다음 턴을 예약한다.
  앞 턴의 사용량을 `usage_wait_s` 안에 못 읽거나, 턴당 상한을 넘었거나, 예산·기한이 모자라거나, 계획에 없는 프롬프트면
  그 뒤 입력은 0이다(`TURN_USAGE_UNKNOWN`·`TURN_OVER_BUDGET`·`TURN_BUDGET_EXHAUSTED`·`UNPLANNED_PROVIDER_INPUT`).
  `!clear` 같은 text command는 턴을 예약하지 않지만 앞 턴 정산과 실행 기한은 똑같이 거친다.
  전사 조회가 느릴 수 있어 예산 확인을 보내기 직전의 마지막 단계로 둔다.
  시작 전에는 예약이 시나리오 전체(프롬프트 수 × 턴당 상한, `deadline_s`)를 담는지도 본다.
- **한 턴의 사용량은 입력과 끝난 응답이 모두 전사에 있을 때만 값이다.** Claude는 그 턴 입력 뒤 `end_turn` 응답의 usage,
  Codex는 그 턴(`turn_id`)의 `token_usage_record`가 마지막 모델 출력 뒤까지 있고, 각 응답의 사용량 합이 턴 누계와 같고,
  `task_complete`가 있어야 한다. Claude도 도구 결과에 짝이 되는 도구 호출 메시지가 빠지면 unknown이다.
  필수 counter가 빠지면 0이 아니라 unknown이다.
  한 턴이라도 unknown이면 실행 전체의 턴·토큰을 unknown으로 보고한다. runner는 예약을 그대로 두고 그 provider를 보류한다.
  이번 턴의 입력이 없는 옛 세션 전사는 0으로 센다.
- 마지막 턴은 시나리오가 끝난 뒤 정산한다. 그 턴이 상한을 넘거나 사용량이 없으면 스모크가 통과했어도 `UNEVALUABLE`이다.
  예산 gate가 실제로 입력을 막은 경우만 빠진 턴을 `UNEVALUABLE`로 완화하고, 모든 입력이 나간 뒤 본 전달 실패는 `FAIL`이다.
- 실행 뒤에도 host를 다시 읽어 `actual_occurrence_key`에 싣는다. 실행 중 바뀌면 계획 key와 어긋나 PASS가 되지 않는다.
- 실행 중 서버 head·boot·binary가 바뀌면 `SERVER_CHANGED_DURING_RUN`이다.

## 관측 불가와 실패

스모크 판정이 FAIL이어도 원인이 관측 실패면 `UNEVALUABLE`이다. 기능 실패로 세지 않는다.

| 관측 | 분류 |
| --- | --- |
| 조회 전송 실패(`TimeoutError`, URL error, HTTP 5xx, 재시도 소진)로 시나리오가 끊김 | `UNEVALUABLE` / `UNOBSERVED_TRANSPORT` |
| 같은 본문이 두 번 이상 전달된 것을 봄(위와 겹쳐도) | `FAIL` |
| 전송 오류 없이 본문이 기한 안에 오지 않음 | `FAIL` |
| 예산 gate가 남은 입력을 막아 시나리오가 끝까지 가지 못함(중복 전달·입력 거절을 본 경우는 `FAIL`) | `UNEVALUABLE` / gate 사유 |

하네스 자체의 재시도 수리는 #7335 범위다.

## 최근 결과 읽기

`GET /api/e2e/continuous/latest`는 이 기기의 마지막 실행을 파일 값 그대로 돌려준다. 판정을 새로 하지 않는다.
런타임 루트 옆 `e2e-continuous/state`의 `status.json`·`summary.json`이 `deploy` 칸, 그 아래 `agy/`의 같은 두 파일이 `agy` 칸이다.

| 값 | 뜻 |
| --- | --- |
| `data` | `ok`, 파일이 없으면 `no_data`, 읽지 못하거나 깨졌거나 1 MiB를 넘거나 schema 1이 아니면 `unknown` |
| `data_reason` | `ok`가 아닌 까닭. 예: `summary_missing`, `summary_malformed` |
| `enabled` | `status.json`의 켜짐 여부 |
| `run` | 마지막 실행의 `run_id`·`head`·시작과 끝 시각(epoch 초)·`result`·`reason`과 시나리오별 상태·답 수·소요 시간·토큰 |

재지 않은 값은 `null`이다. P는 답 수를, agy는 토큰을 재지 않는다. 네 경우 모두 HTTP 200이다.
`result`는 실행이 끝난 때의 판정이라 멈춘 supervisor를 드러내지 않는다. 지금 유효한 판정은 `inspect`나 소비자가 낸다.
파일 경로나 채널 번호가 섞인 사유는 `redacted`로 바꾼다.

## 실패 처분

알리기만 한다. 배포를 멈추거나 되돌리지 않는다. 비PASS 결과는 `summary.json`에 남고 `E2E_CHECK`로 보인다.
operator에게 직접 보내는 전송은 아직 없다.

## agy 확인 (#8120)

agy도 별도 시험 서버 없이 운영 서버의 `adk-agy-e2e` 채널에서 확인한다.

| 때 | 시나리오 | 확인하는 것 | 결과가 남는 곳 |
| --- | --- | --- | --- |
| 배포 뒤 | E-65 | 첫 답, 이어지는 답, `!clear` 뒤 답이 각각 한 번 온다 | 배포 로그의 `turn scenarios: E-50=… E-51=… E-65=…` |
| 하루 한 번 | E-66 | 답하는 중 `!stop`하면 멈추고 다음 답이 온다. 답하는 중 보낸 글이 그 답에 반영된다 | `inspect`의 `E2E_AGY` 줄 |

E-66은 `release_host.py tick`이 본 실행 뒤에 이어서 돌린다. 따로 켜는 설정이나 tick job은 없다. 채널은 실행 중인 서버의
`/api/agents/adk-agy-e2e/session-evidence`가 알려 준 값을 쓴다. 그 에이전트가 없는 서버에서는 돌지 않는다.
상태는 `<state_dir>/agy`에 따로 두고, 간격은 23시간이다. 최근 24시간에 두 번, 합계 16분을 넘기지 않는다.
셀이 바쁘거나 사용량이 바닥났거나 배포 중이면 입력을 보내지 않고 다음 tick에 다시 시도한다.

`E2E_AGY`의 `answers_24h`는 최근 24시간에 채널로 실제 도착한 답의 수다. 요청을 넣었거나 입력을 보낸 횟수는 세지 않는다.
0이면 `reason=NO_ANSWER_E66_24H:<마지막 실행의 사유>`가 붙고, 실행 자체가 없으면 `NO_RUN`이다.
agy는 토큰 사용량을 알 수 없어 `summary.json`의 결과는 `UNEVALUABLE`로 남는다. 기능 판정은 `functional`에 따로 싣는다.

푸터 표시와 이미지 읽기는 이 확인에 넣지 않는다(#10898, #10907). 운영 서버를 재시작하지 않으므로 답하는 중 재시작도 확인하지 않는다.

## agy ACP 장기 턴 배포 확인 (#9802)

운영 확인은 위 E-65·E-66 결과와 별도로 기록한다. mac-mini에서는 ACP 사용 여부, 담당 채널의 매핑, 로컬 `execution_node`의 단일 endpoint, 소켓·인증의 유효성을 담당자가 확인한다. 재기동 경고가 0건이고 해당 채널의 `tui_o_writer_readiness`가 `accepts=true`인지 본다. 인증값이나 대화 본문은 기록하지 않는다.

| 환경·실패 조건 | 확인 기준 |
| --- | --- |
| endpoint 누락·여러 개 / CLI 링크·소켓·인증 불일치 | 셋업 실패 또는 관측 불가로 사유를 남긴다. 기동 직후의 일시적인 provider 409만 준비 기한 안에서 재확인한다. |
| 실행 수명·소유권 | 열린 도구 대기 중 현재 턴의 heartbeat를 확인한다. 정상 종료·중지·authority 변경을 구분한다. 후속 실행은 이전 실행의 clear로 닫히지 않는다. |
| 대상 아닌 턴 | Claude·Codex 턴은 ACP steer·재시작 증거로 세지 않는다. E-66은 답하는 중 멈춤과 답하는 중 온 글만 확인하고 재시작은 확인하지 않는다. |
| 불명 POST | 실패 채널에 재게시나 알림을 보내지 않는다. 별도 `alert_channel_id`의 incident 한 건, 또는 알림 채널이 없을 때 health·품질 이벤트를 확인한다. |

mac-book 12월 19일 10:04·14:42 KST 두 턴은 각각 5분 경계 이후의 원본 도구·결과·최종 답 순서와 해당 턴의 아이디별 게시 영수증을 맞춘다. 같은 카드의 edit는 새 POST와 분리하고, 본문 분할·푸터를 식별한다. 각 턴에 원본 수, POST 수, edit 수, 대응되지 않은 항목과 이유를 적는다. 자료가 없으면 0이 아니라 미관측이다.

배포 후 5분 넘는 도구 호출 1건에서 `did not settle`·잘못된 15분 무응답 안내 0건, 정상 경과 푸터와 전달 순서를 확인한다. 별도 실행에서 5분 뒤 중지, 진행 중 clear 직후 중지의 유휴 안내, 다음 입력의 정확히 한 번 접수를 확인한다. 단위시험은 이 운영 관측을 대신하지 않는다.

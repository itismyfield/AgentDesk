# 런타임 운영 명령

[경로와 변수](topology.md)를 먼저 확인한다. 모든 예시는 대상 호스트에서 실행한다.

## 배포와 개발 검증

- 운영 프로모션은 `adk-release` 스킬과 `scripts/deploy-release.sh`를 따른다.
- 개발 브랜치의 실행 검증은 `scripts/dev-instance.sh`의 격리 인스턴스를 사용한다. 운영 환경 대신 격리 설정을 준비하고, 기동 전 `docs/dev-instance.md`의 검증·승인 조건을 따른다.

## macOS 기본 설치 재시작

대상 포트·서비스 라벨·설치 루트가 래퍼의 인자와 일치할 때만 실행한다. `release`는 운영, `dev`는 기존 dev LaunchAgent가 실제로 설치된 환경에서만 쓴다.

```bash
export AGENTDESK_REPO_DIR
"${AGENTDESK_REPO_DIR:?}/skills/agentdesk-restart/scripts/restart_agentdesk.sh" release
```

외부 `agentdesk-restart` 스킬은 저장소의 래퍼와 같은 버전의 재시작 함수를 사용하도록 아래 명령으로 위임한다. 저장소 갱신 전에 외부 스킬과 설치본 모두 위임하는지 확인한다.

```bash
exec "${AGENTDESK_REPO_DIR:-$HOME/.adk/release/workspaces/agentdesk}/skills/agentdesk-restart/scripts/restart_agentdesk.sh" "$@"
```

래퍼는 새 입력을 보류하고 큐·체크포인트 저장을 요청한다. 수동 재시작은 저장 확인 시간이 지나면 경고 후 계속하므로, 이 경우 기동 뒤 응답 재연결을 확인한다. 핸드오프나 기동에 실패하면 아래 조회와 [복구 절차](recovery-playbook.md)로 원인을 확인한다. 즉시 강제 재시작하지 않는다. 레거시 preview는 별도로 설치된 preview에 한해 `AGENTDESK_PREVIEW_LAUNCHD_LABEL`로 대상 라벨을 명시해야 한다.

## 창 하나를 사용자에게 넘기기

로그인·약관은 `autofill-login`으로 먼저 시도하고 막혔을 때만 `--tried`와 `--blocked`로 넘긴다. 허락만 필요하면 결정 포럼을 쓰고, 사람만 할 수 있는 일(폰 인증·결제·캡차·권한/신뢰)은 `--human-only`(`payment`, `verification`, `captcha`, `trust`)를 고른다. 이유에는 비밀을 넣지 않고, `--no-thumbnail`은 일회용 코드·카드 번호가 보일 때만 붙인다.

```bash
agentdesk screen-handoff --agent writer --channel 42 --title "보고서" --task "저장할 폴더를 골라 주세요" --tried "기본 폴더 저장을 시도함" --blocked "폴더를 고르는 창을 조작할 수 없어요"
agentdesk screen-handoff --agent writer --channel 42 --title "주문" --expect-text "최종 결제 금액" --task "결제를 승인해 주세요" --human-only payment
agentdesk screen-handoff --agent writer --channel 42 --window-id 94 --ego-space "trip" --ego-tab p1 --task "본인 인증을 해 주세요" --human-only verification
agentdesk screen-handoff --agent writer --close "만들 때 받은 링크 또는 close_id"
```

- 브라우저 창 카드는 `--expect-text`(열린 탭 본문의 고유 문구)나 ego lite의 `--ego-space`·`--ego-tab`(`task.handOff()` 사전 호출 금지) 중 하나가 필수다.
- 카드 생성 직전과 ‘화면 열기’ 시 서버가 대상 창 전면·다른 창 가림 없음·기대 문구·배포 미진행을 확인한다. 하나라도 어긋나면 이유를 돌려주고 거절하며, 열기 실패 시 카드는 남고 이유를 에이전트에 알린다.
- 사용자가 카드를 연 뒤 같은 일로 새로 뜬 창이나 다른 앱 창이 앞에 뜨면 가상 디스플레이가 따라가고 닫히면 원래 창으로 돌아간다(열기 전 기존 사용자 창은 옮기지 않고 권한 창은 대신 누르지 않는다).
- 스스로 풀렸으면 `--close`로 바로 닫는다(자기가 연 것만 닫을 수 있고 이미 닫힌 요청도 성공). 원격 카드나 화면 시청 중에는 배포 재시작이 기다리며, 로컬 화면 링크와 정기 작업 대기는 재시작 뒤 이어지지 않는다. `POST /api/handoffs`는 `tried`+`blocked`(한 줄 100자 이내) 또는 `human_only`만 받는다.

## 상태 조회

```bash
launchctl print "gui/$(id -u)/${AGENTDESK_DCSERVER_LABEL:-com.agentdesk.release}"
curl -fsS --max-time 5 "${AGENTDESK_API_URL:-http://127.0.0.1:8791}/api/health"
pgrep -fl 'agentdesk.*dcserver'
tail -n 80 "${AGENTDESK_ROOT_DIR:?}/logs/dcserver.stdout.log" "$AGENTDESK_ROOT_DIR/logs/dcserver.stderr.log"
```

`launchctl`은 macOS에만 적용한다. 설치 방식이 다르면 그 서비스 관리자의 조회를 사용한다. `/api/health`로 서버 요약 상태를, 인증된 `/api/health/detail`의 `mailboxes`로 진행 중인 턴을 확인한다. 둘 다 조회 시점의 관측값이지 재시작 허가는 아니다.

저장소 대조: `skills/agentdesk-restart/scripts/restart_agentdesk.sh`, `scripts/_defaults.sh`, `scripts/dev-instance.sh`, `src/server/routes/domains/runtime.rs`.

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

## 상태 조회

```bash
launchctl print "gui/$(id -u)/${AGENTDESK_DCSERVER_LABEL:-com.agentdesk.release}"
curl -fsS --max-time 5 "${AGENTDESK_API_URL:-http://127.0.0.1:8791}/api/health"
pgrep -fl 'agentdesk.*dcserver'
tmux list-sessions -F '#S'
tail -n 80 "${AGENTDESK_ROOT_DIR:?}/logs/dcserver.stdout.log" "$AGENTDESK_ROOT_DIR/logs/dcserver.stderr.log"
```

`launchctl`은 macOS에만 적용한다. 설치 방식이 다르면 그 서비스 관리자의 조회를 사용한다. `/api/health`로 서버 요약 상태를, 인증된 `/api/health/detail`의 `mailboxes`로 진행 중인 턴을 확인한다. 둘 다 조회 시점의 관측값이지 재시작 허가는 아니다.

저장소 대조: `skills/agentdesk-restart/scripts/restart_agentdesk.sh`, `scripts/_defaults.sh`, `scripts/dev-instance.sh`, `src/server/routes/domains/runtime.rs`.

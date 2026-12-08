---
name: adk-release
description: AgentDesk의 승인된 소스를 운영 런타임에 배포하고, 배포 결과와 Discord 릴레이를 확인한다.
---

# AgentDesk 릴리스 배포

## 시작 전

- 운영 배포 요청이 있을 때만 실행한다. `AGENTDESK_REPO_DIR`은 배포 대상 체크아웃, `AGENTDESK_ROOT_DIR`은 운영 런타임 루트다. 현재 체크아웃이 깨끗하고 최신 `origin/main`과 일치하는지 확인한다. 승인된 이전 커밋을 배포해야 할 때는 스크립트의 `AGENTDESK_DEPLOY_TARGET_SHA` 계약을 따른다.
- 작업 중인 턴을 강제 종료하거나 운영 바이너리를 직접 `cp`로 교체하지 않는다. 재시작·복구 판단은 `agentdesk-runtime-ops`를 따른다.

## 배포

```bash
cd "${AGENTDESK_REPO_DIR:?}"
AGENTDESK_ROOT_DIR="${AGENTDESK_ROOT_DIR:?}" ./scripts/deploy-release.sh
```

이 스크립트가 필요한 빌드, macOS 서명, 바이너리 승격, 재시작 및 health 검증을 관리한다. `agentdesk deploy` CLI는 이 스크립트가 거부하는 `--skip-review`를 넘기는 구형 경로이므로 사용하지 않는다. `--skip-health`도 지원되지 않는다.

- macOS에서 detach 안내가 나오면 스크립트가 출력한 로그 경로를 확인한다. 시작 명령의 반환이나 로컬 단계를 끝냈다는 메시지는 배포 성공이 아니다. 피어가 설정된 배포에서는 피어 결과까지 포함한 최종 `Deploy Complete` 또는 `DEPLOY FAILED`를 확인한다.
- 이미 조사한 특정 degraded 사유 하나 때문에만 승인된 배포가 막힐 때는 `AGENTDESK_DEPLOY_ALLOW_DEGRADED`에 관측된 사유와 전체 일치하는 정규식 하나를 지정할 수 있다. 쉼표로 이어 쓴 목록은 거부된다. 서버·DB·대시보드 실패까지 허용하는 우회 옵션은 아니다. 거부·롤백 시 사유와 기존 바이너리의 상태를 확인한다.
- 의존성 검증이 실패하면 배포 로그의 설치 안내를 따른다. 첫 오류를 건너뛰지 말고 실패 단계부터 확인한다.

## 검증과 보고

```bash
curl -fsS --max-time 5 "${AGENTDESK_API_URL:-http://127.0.0.1:8791}/api/health"
tail -n 80 "${AGENTDESK_ROOT_DIR:?}/logs/dcserver.stdout.log"
```

`$AGENTDESK_ROOT_DIR/runtime/release-source.json`의 실제 배포 소스를 확인한다. health 응답, 기존 작업 세션의 재연결, 승인된 테스트 채널의 응답, 피어별 최종 상태를 함께 보고한다. 태그나 원격 반영은 배포와 별개이며 별도 요청 없이 실행하지 않는다.

저장소 대조: `scripts/deploy-release.sh`, `scripts/lib/deploy_allow_degraded.sh`, `src/cli/client.rs`, `src/server/routes/domains/runtime.rs`, `defaults.json`.

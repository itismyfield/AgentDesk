---
name: agentdesk-runtime-ops
description: AgentDesk Discord 제어 서버를 배포·재시작·복구할 때 진행 중인 작업을 보호하는 운영 절차.
---

# AgentDesk 런타임 운영

- 지속 실행용 `dcserver`를 빌드 디렉터리에서 직접 띄우지 않는다. 설치된 서비스가 사용하는 실행 파일과 설정을 확인한다.
- 정상 서비스는 안전 재시작 래퍼나 배포 스크립트로만 재시작한다. 서버 밖 호스트의 세션은 유지되므로 턴 완료를 기다리지 않는다. health 요청 실패만으로 서버가 내려갔다고 판단하지 않는다.
- `AgentDesk-*` tmux 작업 세션을 삭제하거나 초기화하지 않는다. 작업 세션 자체에서 macOS 재시작 래퍼를 실행하지 않는다.
- `runtime/sessions/`의 입력 FIFO는 읽기에서 멈출 수 있다. 재귀 grep 대신 로그 또는 `find`의 `-type f`로 제한한다.
- 운영자 전용 루틴은 저장소에 올리거나 다른 노드로 무조건 복사하지 않는다. 설정의 `routines.dir`과 저장소 `docs/source-of-truth.md`의 루틴 항목을 따른다.

[명령](references/commands.md) · [경로](references/topology.md) · [복구 절차](references/recovery-playbook.md)

보고에는 실제 실행 파일, 재시작·배포 경로, health 상태, 기존 작업 세션의 유지 및 재연결 여부를 적는다. 경로나 로그를 공유할 때 식별자와 비밀값은 가린다.

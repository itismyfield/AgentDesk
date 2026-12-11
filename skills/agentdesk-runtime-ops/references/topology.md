# 런타임 경로

| 값 | 의미 |
| --- | --- |
| `AGENTDESK_REPO_DIR` | 현재 사용 중인 AgentDesk 저장소 체크아웃 |
| `AGENTDESK_ROOT_DIR` | 관측할 인스턴스의 런타임 루트. 그 아래 `config/agentdesk.yaml`, `bin/agentdesk`, `logs/`를 확인한다. |
| `AGENTDESK_API_URL` | 대상 인스턴스의 API 주소. 기본 release 포트는 `defaults.json` 참조. |
| `AGENTDESK_DCSERVER_LABEL` | release LaunchAgent 라벨. 기본값은 `com.agentdesk.release`. 실제 plist와 일치해야 한다. |

재시작 래퍼는 `AGENTDESK_ROOT_DIR`을 읽어 대상을 바꾸지 않는다. `dev`·`release` 인자에 따라 사용자 홈의 기본 설치 디렉터리와 기본 라벨을 사용한다. 사용자 지정 라벨이나 격리 인스턴스는 이 래퍼 대신 해당 설치의 관리 절차를 따른다.

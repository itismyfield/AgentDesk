---
name: bind-agentdesk
description: 직접 시작한 Claude 또는 Codex 대화를 새 AgentDesk 스레드로 이어 열도록 등록한다. 채널 이름이나 번호를 지정할 수 있다.
---

사용자가 직접 요청하면 현재 세션에서 `agentdesk bind`를 한 번 실행한다. 채널을 지정했으면 한 개의 인자로 안전하게 인용해 `agentdesk bind -- <채널>`로 넘긴다.

성공하면 답의 첫 문단으로 서버의 `notice`를 그대로 전한다. 원래 창을 닫으면 AgentDesk의 다른 세션처럼 권한을 묻지 않고 이어서 실행한다. 원하지 않으면 닫기 전에 `/unbind-agentdesk`를 입력한다. Codex에서는 `$unbind-agentdesk`를 쓴다.

다음 문단에 반환된 스레드 링크를 보여 준다. 원래 프로세스가 끝날 때까지 글이 대기하므로 같은 대화를 다른 창에서 다시 열지 않도록 안내한다. 실패하면 CLI가 전한 까닭을 알린다.

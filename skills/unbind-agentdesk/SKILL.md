---
name: unbind-agentdesk
description: 현재 대화와 AgentDesk 스레드의 연결 해제를 예약하고 작업 창은 그대로 둔다.
---

사용자가 직접 요청하면 현재 세션에서 `agentdesk unbind`를 한 번 실행한다. 성공하면 스레드 번호와 해제 예약을 알린다. 진행 중인 답을 마친 뒤 연결이 끊기며 창은 계속 사용할 수 있다. 실패하면 CLI가 전한 까닭을 알린다.

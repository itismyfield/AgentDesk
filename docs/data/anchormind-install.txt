anchormind 저장소(`https://github.com/JinHo-von-Choi/anchormind`)를 내 환경에 클론하고, `docs/INSTALL.md`와 `SKILL.md`를 읽어 다음을 수행해 줘:

1. 시스템 요구사항 확인 (Node.js, PostgreSQL, Redis 가용성)
2. `npm install` 및 `bash setup.sh`로 의존성·.env 생성
3. PostgreSQL과 Redis가 없으면 설치하거나 Docker Compose 권장 구성 제시
4. 마이그레이션(`npm run migrate`) 실행
5. `node bin/memento.js health`로 헬스 체크 통과 확인
6. 현재 사용 중인 AI 클라이언트(Claude Code/Cursor/Codex)의 MCP 설정에 AnchorMind 등록
7. `mcp__anchormind__context` 호출로 동작 검증 (master 키이면 `mcp__anchormind__memory_stats`도 가능)

각 단계 결과를 표로 보고하고, 실패하면 `docs/getting-started/troubleshooting.md`를 참고해 자동 복구를 시도해 줘.

## 무엇이 바뀌나요

사용자에게 달라지는 동작과 그 이유를 적어 주세요.

## 어떻게 확인했나요

실행한 시험과 관찰한 결과, 생략한 항목과 이유를 적어 주세요.

<details>
<summary>자세한 내용</summary>

관련 이슈는 병합으로 닫을 때 `Closes #번호`, 배포 뒤 닫을 때 `Refs #번호`를 별도 줄에 적습니다.

## WorkFingerprint

- 담당자와 변경 범위, 주요 파일
- 실행 기록, 위험과 복구 방법
- 확인한 관련 PR과 이슈, 중복되지 않는 이유

## Queue Hygiene & Merge-Readiness checklist

- [ ] 열린 PR과 중복이 없고, 변경이 없다고 보고했다면 실제 파일 차이가 없는지 확인했다.
- [ ] 오래된 브랜치와 임시 파일을 정리하고 `scripts/pr_cap_check.sh`로 크기를 확인했다.
- [ ] 에이전트가 알아야 할 동작이 바뀌었으면 `prompts/agentdesk-runtime-guide.md`도 같은 PR에서 갱신했는가?
- [ ] 문서만 바꿨다면 docs-only 표시와 대조한 자료를 남겼다.

## Dashboard / UI checklist

- [ ] 기존 기능을 보존하고 데스크톱과 모바일에서 확인했다.
- [ ] 아바타는 `AgentAvatar`로 표시하고 새 API는 `request`에 zod 응답 파서를 전달한다.

</details>

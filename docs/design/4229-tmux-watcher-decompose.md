# design-4712 — [T3 이전 tmux watcher](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher.rs) 분해 슬라이스 (릴레이 안정화 병목 해소)

**#4229 미추진 종료.** 하나의 tmux 감시 모듈에 모여 있던 전송 전 검사,
종료 처리, 전달 기록 갱신을 분리하려던 설계다.

## 적용한 결정

분해와 전달 동작 변경을 별개로 진행했다. 종료 토큰 갱신(#4993),
전송 직전 검사(#5074), 종료 응답 전송 계획(#5085)을 각각 분리했다.
이때 전송 확인과 전달 위치 갱신, 전송 권한 해제의 순서를 유지하는 것이
핵심 제약이었다.

## 이후 변경

설계 검토에서 후속 작업용으로 60줄을 미리 확보하자는 안의 근거가
무효로 판정됐다. 해당 수치는 승인된 여유분이 아니다.

#7651의 T3에서 기존 tmux 호스트 경로와 감시 모듈을 제거했다.
남은 분해 순서와 모듈별 줄 수 목표는 이로써 적용 대상이 사라졌다.

[설계 원문 (d77584b848)](https://github.com/itismyfield/AgentDesk/blob/d77584b848507aedd47148fc5aac67b69b9bb79c/docs/design/4229-tmux-watcher-decompose.md)

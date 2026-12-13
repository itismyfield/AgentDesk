# #8657 Claude 첫 실행 종료 뒤 writer 채택

첫 원장 읽기에 후계 바인딩이 이미 들어 있으면 일반 late takeover의 기준점이 후계를 지나간다. 원장을 읽은 뒤 실행이 바뀌어도 Legacy에서 옛 전사의 전달 범위를 증명할 수 없으면 채택이 보류된다.

일반 채널의 첫 채택은 저장소가 생기기 전에 선행 실행이 출력 없이 끝났음을 증명할 수 있는 경우에 후계 전사를 처음부터 읽는다. 종료 증거는 같은 tmux 이름, 실행 nonce, 전사 식별자, 호스트와 바인딩 범위를 지목하고 후계 바인딩보다 먼저 기록돼야 한다. 새 전사는 첫 출력 전이어야 한다. intake fence를 잡은 뒤 채택 잠금에서 두 전사와 바인딩, 송신 카운터, 저장소를 다시 검사한다.

| 경계 | 구현 |
| --- | --- |
| tmux 새 실행 및 정리 | [`tui_session_launch::first_writer_end` (historical)](https://github.com/itismyfield/AgentDesk/blob/f83ab2a45e2889d5193c04e823d53214e4fe5cd9/src/services/claude/tui_session_launch/first_writer_end.rs)가 nonce 표지를 읽을 수 있을 때 종료 증거를 보관한다. 기존 `TmuxHost`가 세션 부재, pane liveness 및 PID를 관측한다. kill 경로는 옛 PID와 프로세스 그룹의 종료도 확인한다. |
| `!clear` | `tui_o/store/clear_end.rs`가 기존 `confirmed_clear` 증거와 별도 파일의 launch 종료 증거를 첫 채택에 제공한다. |
| 부팅과 실행 교체 | [`claude::first_successor` (historical)](https://github.com/itismyfield/AgentDesk/blob/f83ab2a45e2889d5193c04e823d53214e4fe5cd9/src/services/tui_o/writer/late_adopt/claude/first_successor.rs)가 선행 종료와 후계의 고유 바인딩을 대조한다. 기존 채택 경로에서 건너뛴 후계에 적용한다. |
| 스레드 | [`late_adopt::claude` (historical)](https://github.com/itismyfield/AgentDesk/blob/f83ab2a45e2889d5193c04e823d53214e4fe5cd9/src/services/tui_o/writer/late_adopt/claude.rs)의 보호된 자식 스레드가 별도 진입 경로를 사용한다. |

## 검사

`WriterClaudeFirstBefore.cfg`는 `LateClaudeEligibleCommits` 위반을 기대한다. `WriterClaudeFirstAfter.cfg`는 첫 출력 전 자격이 유지될 때의 진행, 단일 커밋, 기존 저장소와 미결 출력의 보호를 검사한다. 기대 결과는 `expected.tsv`에 등록한다.

`late_claude_first_output_after_failed_first_session`은 운영 teardown과 바인딩 기록 API로 writer 시작 전후의 실행 교체를 재현한다. 후계 전사가 offset 0에서 열리고 첫 본문이 한 번 게시되는지, 선행 출력이 미결이면 채택을 보류하는지 검사한다.

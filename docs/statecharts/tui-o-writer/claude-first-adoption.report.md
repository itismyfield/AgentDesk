# #8657 첫 Claude 실행 종료 후 writer 최초 채택

첫 원장 읽기에 후계 바인딩이 포함되면 `takeover_after`가 그 바인딩 뒤에 고정된다. 원장을 읽은 뒤 회전하더라도 옛 source의 Legacy 전달 표본이 없으면 `owed`가 남는다. 이 두 경우에 기존 판정이 통과시키지 못한 후계 바인딩을 다시 판단한다. 첫 저장소를 만들기 전이며, 같은 pane의 서로 다른 실행 nonce가 옛 source와 후계 source를 각각 가리켜야 한다. 옛 실행 종료는 후계 launch 이전의 정확한 원장 좌표와 대조한다. 옛 전사는 물리 파일과 레코드를 확인하고, 후계 전사는 첫 출력 전의 prefix를 확인한다.

## 진입점

| 진입점 | 코드 좌표 | #8657 최초 채택 |
| --- | --- | --- |
| 부팅 또는 writer 재시작 | `src/services/tui_o/writer/host/recover.rs:81`, `src/services/tui_o/writer/host/first_init.rs:69`, `src/services/tui_o/writer/late_adopt.rs:208` | 저장소가 없고 이미 원장에 있는 두 실행을 모두 증명할 수 있으면 후계의 첫 바인딩을 판단한다. 기존 init은 부팅 복원 경로가 연다. |
| 일반 Claude 채널의 새 실행 | `src/services/claude.rs:1726`, `src/services/claude.rs:1789`, `src/services/claude/tui_session_launch/first_writer_end.rs:124` | 다음 실행의 첫 판정에 죽은 pane이 남아 있으면 정리 직전 nonce와 source를 확보한다. 정리 뒤 pane, PID와 그룹의 종료 및 원장 좌표를 확인해 후계와 대조할 증거를 남긴다. |
| 일반 Claude 채널 강제 종료 뒤 재시작 | `src/services/turn_lifecycle.rs:492`, `src/services/provider_teardown.rs:91`, `src/services/claude/tui_session_launch/first_writer_end.rs:111` | 종료 기록을 시도한 뒤 임시 파일을 정리한다. stop에서 pane이 이미 내려간 경우에는 표지가 남아 있는 동안 세션의 부재를 다시 확인한다. |
| 보호된 자식 스레드 | `src/services/tui_o/writer/late_adopt/claude.rs:41`, `src/services/tui_o/writer/late_adopt/claude.rs:51`, `src/services/tui_o/writer/late_adopt/claude/first_successor.rs:22` | 기존 자식의 launch, resume, 전달 보류 판정이 맡는다. |
| `!clear` 후 새 실행 | `src/services/discord/commands/control/clear_teardown.rs:129`, `src/services/discord/commands/control/clear_teardown/clear_end_record.rs:166`, `src/services/tui_o/store/clear_end.rs:147` | 기존 clear의 확인된 종료 기록과 후계 바인딩을 대조한다. 저장소가 이미 있으면 기존 회전 경로가 맡는다. |

## 전이와 코드

| 전이 | 코드 좌표와 판단 |
| --- | --- |
| `LateClaudeEnd` | `src/services/claude/tui_session_launch/first_writer_end.rs:54`, `src/services/claude/tui_session_launch/first_writer_end.rs:124`, `src/services/discord/commands/control/clear_teardown/clear_end_record.rs:52`. 확인된 종료에 pane, source, nonce, 바인딩 좌표를 남긴다. |
| `LateBind` | `src/services/tui_o/writer/late_adopt/claude/first_successor.rs:22`, `src/services/tui_o/writer/late_adopt/claude.rs:351`. 종료 뒤 다른 nonce의 현재 고유 바인딩을 찾는다. |
| `LateJudge` | `src/services/tui_o/writer/late_adopt/claude.rs:287`, `src/services/tui_o/writer/late_adopt/claude/prefix.rs:18`, `src/services/tui_o/writer/late_adopt/claude/prefix.rs:57`, `src/services/tui_o/store/mod.rs:273`. 저장소 부재와 옛 미결 출력 부재를 확인하고 현재 prefix를 판단한다. |
| `LateNativeOutput`, `LateLegacySend`, `LateClaudeFenceChange` | `src/services/tui_o/writer/late_adopt/codex.rs:443`, `src/services/tui_o/writer/late_adopt/codex.rs:486`. fence 사이의 출력을 비롯해 전사 판독, 바인딩, 저장소, Legacy 송신 카운터 변화를 최종 판정에 반영한다. |
| `LateCommit` | `src/services/tui_o/writer/activation.rs:225`, `src/services/tui_o/writer/late_adopt/codex.rs:443`, `src/services/tui_o/writer/late_adopt/codex.rs:549`. intake fence를 잡은 채 채택 잠금에서 다시 검증하고 현재 source 하나를 offset 0으로 커밋한다. |

## TLC 결과

`scripts/ci/statecharts_tlc.py`의 `check_cfg`로 TLC 1.7.4와 fairness 사전 검사를 실행했다.

| 구성 | 실행 | 결과 |
| --- | --- | --- |
| `WriterClaudeFirstBefore.cfg` | 2 | `LateClaudeEligibleCommits` 위반. 첫 원장 읽기에 이미 기록된 후계는 `takeoverAfter`에 걸리고, 읽기 뒤에 바인딩된 후계는 옛 전달 표본이 없으면 `owed`에 걸린다. |
| `WriterClaudeFirstAfter.cfg` | 2 | 위반 없음. 첫 출력 전까지 증거가 유지되면 채택하며, 최대 한 번 커밋하고 기존 저장소와 미결 출력을 보호한다. |
| `WriterCodexLateFencedDesign.cfg`, `WriterCodexLateBufferedDesign.cfg` | 7 | 위반 없음. |
| `WriterAdoptionMain.cfg` | 8 | 원장 `expected.tsv`에 등록된 기존 위반 5개가 재현됐다. |

모델은 후계 출력을 기다리는 동안 자격이 유지된 경우의 진행을 검사한다. Rust 회귀 시험은 `src/services/tui_o/writer/late_adopt_host_tests.rs:91`에 있다. 범주 ① 실제 이슈 회귀, ② 전달 불변식. 운영 teardown으로 remain-on-exit pane과 살아 있는 pane을 각각 정리한다. nonce 표지 삭제 뒤 들어온 바인딩, 기존 init, 옛 미결 출력도 같은 시험에서 비교한다.

## #8653 반영 뒤 실기 확인

#8653과 이 변경을 함께 배포한 환경에서 신뢰 기록이 없는 작업 폴더로 일반 Claude 에이전트 하나를 만든다. 별도 테스트 채널에서 옛 실행의 바인딩을 확인하고 출력 없이 종료한 뒤, remain-on-exit pane이 남은 상태를 다음 시작에서 정리하게 한다. 강제 종료와 임시 표지 정리 경로도 같은 관측 기준을 적용한다.

채널 메시지 ID, 옛 nonce와 source, 후계 바인딩 좌표, 종료 증거, writer가 채택한 init을 기록한다. 합격하려면 init origin이 `LateClaudeTakeover`여야 하고, 후계 source 하나의 `delivery_start`가 0이어야 한다. 후계 첫 본문은 O 게시 1건, Legacy 중복 게시 0건이어야 한다.

착지 배치에서 `ARCHITECTURE.md`의 SRC TREE를 재생성한다.

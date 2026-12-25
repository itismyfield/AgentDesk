# Claude 루트의 첫 init과 출력 소유권

Refs #9307

`WriterAdoption.tla`의 `ClaudeRootSpec`은 로컬에서 선택된 루트 하나를 다룬다. 빈 저장소와 기존 init, 이전 전사 유무, 호스트 설정, 처리 중인 입력, 게이트 소유 여부를 독립적으로 바꾼다. 게이트를 한 번 잃거나 프로세스가 한 번 재시작할 수 있다. 실행 허가가 없는 루트도 writer 준비를 끝낼 수 있다.

| 전이 | 구현과 판정 |
|---|---|
| 부팅 | `channel_policy.rs`의 `seed_candidate`가 새 루트를 예약한다. `cutover/intake_route.rs`의 `prelaunch_in`이 첫 입력을 보류한다. |
| 첫 init | `writer/host/first_init.rs`의 `prelaunch_once`가 소유권과 입력 상태를 확인한다. `writer/adoption.rs`의 `pin_for_prelaunch`와 재검사가 이전 전사의 끝을 고정한다. |
| 소유권 상실과 재시작 | 이전 게이트에서 얻은 판정은 폐기한다. `writer/host.rs`의 `host_channel`은 저장된 init을 복구한다. |
| 실행과 게시 | `turn_host.rs`의 `configured_plan`은 루트 시작 전 writer 준비를 확인한다. 첫 답은 한 번 게시한다. 보호 스레드와 Codex에는 별도 경로가 있다. |

`ClaudeOwnership`은 첫 쓰기 시점의 게이트 소유, 준비된 writer의 init, 실행에 필요한 호스트를 검사한다. `ClaudeFirstInit`은 init 한 번, 기존 전사의 경계 보존, 첫 답의 중복 방지를 검사한다. 진행 전이에 약한 공정성을 적용하고 일시적인 입력 보류와 게이트 상실이 해소된다고 가정한다. 영구적인 저장소 고장이나 실행 거절은 진행 보장 범위에서 제외한다.

| 설정 | TLC 결과 |
|---|---|
| `WriterClaudeFirstAfter.cfg` | 소유권·첫 init 불변식과 준비·첫 답 진행 속성 모두 통과 |
| `WriterClaudeFirstBefore.cfg` | 바인딩을 먼저 요구하면 새 루트에서 실행과 init이 서로 기다린다. 예상한 `ClaudeRootReady`와 `ClaudeFirstDelivered` 위반 두 개만 재현 |
| `WriterAdoptionAllOAfter.cfg`, `WriterCodexLateFencedDesign.cfg` | 공통 소유권과 Codex 회귀 통과 |

`scripts/ci/statecharts_tlc.py`에 위 네 설정과 해당 기대 행만 제공했다. 11회 실행, 4/4 일치, 미완료 0건, `STEP_RC=0`.

Rust 회귀는 `every_selected_channel_has_an_output_owner_after_boot`, `a_new_herdr_claude_root_is_ready_before_its_first_launch_and_posts_its_first_output`, `a_herdr_claude_root_restarted_after_ended_legacy_sessions_posts_only_new_output`에서 확인한다.

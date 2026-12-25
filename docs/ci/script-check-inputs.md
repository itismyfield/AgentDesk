# Script checks 입력과 자체 시험 선택

`scripts/ci-script-checks.sh`의 입력이 선언된 소스 검사(a)와 스크립트 자체 시험(b)은 해당 입력이 PR 변경 목록과 겹칠 때 실행한다. 현재 검사 목록은 `SCRIPT_CHECK_LIST=1 scripts/ci-script-checks.sh`로 확인한다.

선택 입력의 정본은 `scripts/ci/script_check_inputs.py`와 각 검사 파일(`scripts/ci/checks.d/*.sh`)의 `# self-test-inputs:` 선언이다. 다음 공통 입력을 항상 더한다. 넓은 scripts/tests glob은 import·source·fixture 복사의 전이 의존성을 보수적으로 포함한다.

`scripts/ci-script-checks.sh`, `scripts/ci/checks.d/**`, `scripts/ci/script_check_inputs.py`, `scripts/ci/script_check_gate.py`, `scripts/ci/script_check_timing.sh`, `tests/test_script_check_inputs.py`, `.github/workflows/**`, `scripts/ci/generated_artifact_report.py`

PR의 changes job이 기존 단일 `dorny/paths-filter@v4` step의 JSON 파일 목록을 전달한다. comment-only gate의 정확한 필터 집합에도 자체 시험 입력 필터를 포함한다. 루트 `*`와 하위 `*/**`를 OR해 새 디렉터리·숨김 경로도 포함한다. 파일의 존재 여부로 거르지 않으므로 삭제도 선택한다.

PR 이외의 push·schedule·workflow_dispatch, changes 실패/skip, 누락/빈/잘못된 JSON 목록에서는 a+b 전체를 실행한다. helper 실행 실패도 PR에서 전부 실행으로 되돌린다. 검사를 건너뛰면 묶음 banner 아래 `skipped: 입력 변경 없음 (<입력 경로들>)` 한 줄이 남는다. shard job은 계속 실행되며 기존 CI required 집계는 네 job의 성공을 요구한다.

main은 네 shard에서 a+b 전체를 실행한다. nightly는 기존 정적 검사를 유지하고 `SCRIPT_CHECK_SELF_TESTS_ONLY=1`로 b 전체를 실행한다. schedule을 허용하지 않는 giant inventory evaluator까지 새로 호출하지 않기 위한 모드다. 이 모드는 자식 시험에 상속하지 않는다. nightly의 자체 시험 목록을 읽을 수 없거나 목록이 비면 실패한다. `SCRIPT_CHECK_LIST=1`의 전체 shard/TAB/title 출력은 유지한다.

# Claude·Codex 부팅과 채택 시 턴 모드

모델의 시작 조건은 출력 소유가 확정되고 부모 정책에서 선택된 채널이다. 부팅과 실행 중 채택은 모두 confirm_selected를 사용한다. 자식 채널은 부모 정책으로 선택하고 자식 ID를 확정한다. 기존 행, 실행 종료 기록, 원본 보관 여부는 입력 전달을 막지 않는다.

CodexTakeoverAfter.cfg는 최초 상태와 재시작 이후 확정 여부, 입력 유실과 중복을 검사한다. Deliver에만 전달 공정성이 필요하다. 이전 설정들은 과거 종료 증거를 기다리던 정책의 반례를 보존한다.

[채택 이후](takeover-after.chart.mmd) · [이전 정책](takeover-before.chart.mmd)

# TUI O reader retirement

A Codex source without a sealed execution end may retire once binding history proves a replacement in the same pane, its successor has captured a record and the old source is fully captured. The pathname must still identify the retained file. The writer verifies the durable cursor's prefix and EOF.

[`aged_replacement_due`](../src/services/tui_o/writer/rotation/idle_reader.rs) uses `HOSTED_UNPROVEN_SILENCE` for directly hosted Codex channels and `RETIRED_WATCH` for other Codex channels. The mtime age survives a writer restart. The fingerprint (identity, size, mtime and change time) must remain stable for `RETIRE_QUIET` again after resume. See the [rotation constants](../src/services/tui_o/writer/rotation.rs).

A recent write, an unread tail, an unresolved successor, or unknown replacement history keeps the reader active. Retirement only changes the durable cursor and reader watch; it does not delete the transcript or retained spool. Existing provider end proofs retain their shorter quiet retirement path. Claude's retirement policy is unchanged.

Growth during the watch restores the cursor, resumes capture and raises `RetiredSourceGrew`. A growing old reader still raises `SourceStillGrowing`.

The writer reconciles `reader_retention_stalled` after retirement and clears it when no qualifying readers remain. A Claude source held only because its [last user or assistant dialogue](../src/services/tui_o/writer/actor/automatic_age.rs) is too recent does not count. An unknown dialogue age (oversized transcript, missing or invalid timestamp, changed prefix) or an old dialogue still counts. The writer checks the age again when the fingerprint changes. After a successful cursor write, look for `cleanup retired drained source after long silence` with the source and offset.

## 세션 회전과 기록 읽기

```mermaid
stateDiagram-v2
    [*] --> Wait
    state "다음 신호 또는 타이머 대기" as Wait
    state "바뀜 확인" as Observe
    state "건너뜀" as Skip
    state "다시 읽음" as Read
    state "추가된 구간 읽기" as Append
    state "회전과 입력 처리" as Poll
    Wait --> Observe: 타이머 만료
    Wait --> Observe: 입력, 바인딩, 소유권 또는 저장소 신호
    Observe --> Skip: 검증한 파일과 처리 위치가 같음
    Skip --> Wait: 독립 작업이 없으면 reader 수만 갱신
    Skip --> Poll: 종료 증거 대조나 입력 처리가 남음
    Observe --> Append: 같은 파일에서 검증한 구간 뒤로 진행
    Observe --> Read: 최초 관측, 교체, 축소, 같은 길이의 변경 또는 경계 변경
    Append --> Read: 이전 끝부분 또는 누적 해시 불일치
    Append --> Poll: 새 구간 검증 성공
    Read --> Poll: 현재 기록과 읽기 결과 일치
    Read --> Wait: 읽는 중 변경 또는 동기화 실패로 보류
    Poll --> Wait: 처리 후 중단과 대기 작업 확인
```

파일을 건너뛰어도 회전 증거와 등록 입력은 각각 다시 판단한다. 경로가 다른 파일을 가리키거나 파일이 커서보다 짧으면 이전 커서로 계속 읽지 않는다. 이미 처리한 내용의 변경이 확인되면 해당 기록의 처리를 중단한다. 종료 증거는 동기화에 성공한 세대만 재사용한다.

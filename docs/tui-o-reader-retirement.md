# TUI O reader retirement

A Codex source without a sealed execution end may retire once binding history proves a replacement in the same pane, its successor has captured a record and the old source is fully captured. The pathname must still identify the retained file. The writer verifies the durable cursor's prefix and EOF.

[`aged_replacement_due`](../src/services/tui_o/writer/rotation/idle_reader.rs) uses `HOSTED_UNPROVEN_SILENCE` for directly hosted Codex channels and `RETIRED_WATCH` for other Codex channels. The mtime age survives a writer restart. The fingerprint (identity, size, mtime and change time) must remain stable for `RETIRE_QUIET` again after resume. See the [rotation constants](../src/services/tui_o/writer/rotation.rs).

A recent write, an unread tail, an unresolved successor, or unknown replacement history keeps the reader active. Retirement only changes the durable cursor and reader watch; it does not delete the transcript or retained spool. Existing provider end proofs retain their shorter quiet retirement path. Claude's retirement policy is unchanged.

Growth during the watch restores the cursor, resumes capture and raises `RetiredSourceGrew`. A growing old reader still raises `SourceStillGrowing`.

The writer reconciles `reader_retention_stalled` after retirement and clears it when no qualifying readers remain. A Claude source held only because its [last user or assistant dialogue](../src/services/tui_o/writer/actor/automatic_age.rs) is too recent does not count. An unknown dialogue age (oversized transcript, missing or invalid timestamp, changed prefix) or an old dialogue still counts. The writer checks the age again when the fingerprint changes. After a successful cursor write, look for `cleanup retired drained source after long silence` with the source and offset.

# Hook transcript refresh

Baseline `a0f46b03165bf3d37eccadbebc0d62eb47464b21`. The proposed
transition refines the source labels in `WriterRebound.tla`, the proof recovery
in `NoticeEvidence.tla`, and exact scope in
`../input-single-path/NativeInputTerminal.tla`. Each source has a session,
path, inode and device. The model tracks one native turn and begins with a
nonzero cursor frontier under the original device. Native settlement is
modeled for the same execution nonce across an application restart. The
device change is a writer stat input; native history still stats the file
on its original OS device. On a real OS device change, native history’s exact
stat checks can still hold the ticket, even with the same nonce.

```mermaid
stateDiagram-v2
    [*] --> Stored
    Stored --> Stored: Hook from another execution
    Stored --> Committed: Own hook verifies and logs the source
    Committed --> Staged: Matching session, path and inode carry frontier
    Staged --> Committed: Restart discards staged files before intent
    Staged --> Install: Intent is durable
    Install --> Applied: Install all files or roll forward at restart
    Committed --> Applied: Compaction starts at the new file head
    Applied --> Proved: Capture and census use the applied binding
    Proved --> NoticeSettled: Owned notice is excluded
    Proved --> Recorded: Exact file and binding sequence still match
```

| Case | Before | Proposed transition |
| --- | --- | --- |
| Own hook with the writer device shifted | Cursor and observations keep the old device. Native outcome and notice stay pending. | Apply the new identity at the retained offset and prefix. Where native history still validates its original device, the outcome and owned notice settle. Existing output posts zero times. |
| Compaction changes session and path | A source switch starts a separate frontier. | Capture begins at the new file's head. The model allows one new output post. |
| Hook from another execution | Pane name mismatch must leave the binding alone. | The binding and cursor stay on the original file. This hook enables no settlement. |
| Restart before durable intent | No cursor transfer. | Recovery keeps only the original key and cursor frontier. The next application can retry. |
| Restart after durable intent | No cursor transfer. | Recovery installs only the new key before allowing reads. The checkpoint can still lag. The saved frontier produces zero re-posts. |

TLC 1.7.4 checks the refresh and first-pin configs. `Before` disables the original refresh and
breaks `OwnedHookSettles`. `ReviewBefore` keeps refresh enabled and breaks
`OldTicketSettles` and `BootStopApplied`. `After` checks the original six safety
invariants and five liveness properties, plus the failed-turn properties below.

| Review case | ReviewBefore | After |
| --- | --- | --- |
| Keyed ticket survives an application restart with the same nonce | Settlement stays pending after the current cursor is installed. | The writer’s device lineage admits the original ticket in the fixture; native history still validates its actual stat. It records one outcome. Existing output is posted zero times. |
| Same UUID Stop arrives before pane recovery | The receiver consumes the Stop and never applies its refresh. | The receiver keeps the request retryable. After restoration the same request applies the refresh. |

A same-session refresh requires an existing verified pin for the bound
source. The normal registration path can still verify its matching first
stat. `UnregisteredBefore` permits the refresh to mint a first pin from a
matching first record after absent registration or inode replacement and
breaks `FirstPinIsVerified`. The verified-pin gate preserves
`RegisteredPinAppears` and rejects a foreign first record.

Weak fairness assumes hook intake, pane restoration, staging, intent commit,
application, capture, observation, notice settlement and outcome recording can each finish when enabled. One restart can discard an
observed proof at any point.

Both key files can exist while an intent is committed. The model withholds
observation during that phase and requires one matching key whenever
publication is complete. A restart before intent commit discards staged
files. A restart after commit rolls forward the source and frontier, then
the writer can advance the checkpoint. The model abstracts deduplication, storage layout and durable notice projection.

## Failed turn

Claude writes an API error row but no guaranteed native closer when a turn
fails. `StopFailure` supplies the missing end. It names the opener of the
running turn, so it can be stored before or after the error row. The
`stopFailure` case adds that durable end to the source refresh above. The model
keeps the live capture, the input settlement and the output posts apart.

```mermaid
stateDiagram-v2
    state "Transcript and hook" as T {
        [*] --> Open
        Open --> EvidenceFirst: Own StopFailure is stored
        Open --> ErrorFirst: Claude writes the error row
        EvidenceFirst --> Both: Claude writes the error row
        ErrorFirst --> Both: Own StopFailure is stored
        ErrorFirst --> Superseded: Next prompt overtakes the hook
    }
    state "Live capture" as C {
        [*] --> Capturing
        Capturing --> RowCaptured: Error row is captured
        RowCaptured --> ClosedFailed: End names this opener, or a closer row follows
    }
    state "Input settlement" as S {
        [*] --> Pending
        Pending --> Failed: Capture closed the turn as failed
        Pending --> Completed: Capture closed the turn without an error
    }
    state "Output" as O {
        [*] --> NoFooter
        NoFooter --> Footer: Durable end or closer row
    }
```

| Transition | Code | Rule |
| --- | --- | --- |
| Hook registered | `src/services/claude_tui/hook_bundle.rs:23` | Claude only. |
| `Hook` | `src/services/tui_prompt_dedupe/binding_events.rs:112` | `StopFailure` refreshes the source as `Stop` does. |
| `WriteError` | `src/services/agent_protocol/claude_record.rs:98` | Claude writes the row. One shared predicate names it as the failure of its turn. |
| `Receive` | `src/services/claude_tui/hook_server.rs:380`, `src/services/claude_tui/hook_server/observation_ingress.rs:334`, `src/services/tui_o/writer/physical_end.rs:73`, `src/services/tui_o/writer/physical_end.rs:86` | The pane, execution nonce, session, path and prompt id must match the open turn, and its opener must not be newer than the hook. The error row is not required. Only a missing opener row returns 425, for up to ten seconds. |
| `Free` | `src/services/claude_tui/readiness/mod.rs:801`, `src/services/claude_tui/readiness/mod.rs:221` | The hook and the failed tail together admit the next input. The next prompt expires the hook. |
| `CaptureError` | `src/services/tui_o/writer/pieces.rs:518` | The error row is posted unchanged. |
| `CloseFailed` | `src/services/tui_o/writer/input_facts/native.rs:668`, `src/services/tui_o/writer/actor/publishing.rs:163`, `src/services/tui_o/writer/rotation/owe.rs:651` | The native projection closes after it has read the error row, in either order of arrival. |
| `NativeCloser` | `src/services/tui_o/writer/input_facts/native.rs:657` | A closer row right after the error row also closes the turn as failed. |
| `SettleInput` | `src/services/discord/turn_finalizer/native_effects.rs:314` | A failed turn is stored as `failed`. Its input still counts as consumed, so it is never submitted again. |
| `PostFooter` | `src/services/tui_o/writer/restart_end.rs:412`, `src/services/tui_o/writer/restart_end.rs:388`, `src/services/tui_o/writer/pieces.rs:453` | The turn footer is derived once from the durable end. |
| `Reopen` | `src/services/tui_o/writer/input_facts/native.rs:445`, `src/services/tui_o/writer/stale_backlog.rs:234` | A replay closes the same turn at the same row. Unit keys do not change. |
| Korean cause and action | `src/services/turn_summary_line.rs:66` | Limit, model and authentication only. |

Every entry point that can end the turn:

| Entry point | Effect |
| --- | --- |
| Receiver mounted at `src/server/web_surface.rs:37` | Installs the recorder before the route can accept a hook. |
| Native closer (`turn_duration`, `stop_hook_summary`) before the hook | The turn is already closed, so no end is recorded. |
| Interrupt row | The turn is already closed, so no end is recorded. |
| `StopFailure` with `agent_id` | Belongs to a subagent and leaves the parent turn open. |
| `/effort` restart | Uses the same record without a failure. Its footer behavior is unchanged. |

`After` also checks the rules below. Each control changes one switch and breaks
the named rules.

| Control | Change | Broken rules |
| --- | --- | --- |
| `FailureIgnored` | The hook is dropped. | `FailureCloses` |
| `FailureEarlyHookLost` | A hook that arrives before the error row is consumed without evidence. | `FailureCloses` |
| `FailureLiveStuck` | An end stored before the row is captured never closes the live turn. | `FailureCloses` |
| `FailureStoredCompleted` | The settlement stores every closed turn as completed. | `FailureIsNotSuccess`, `FailureCloses` |
| `FailureUnscoped` | Any hook ends the current turn. | `OnlyOwnFailureCloses` |
| `FailureKeepsInputHeld` | Readiness ignores the hook. | `FailureFreesInput` |

`FailureCloses` requires the closed capture, the failed settlement, one error
post and one footer. It holds even when the next prompt starts before the
capture. The only exception is a hook that first arrives after the next prompt,
which closes nothing. The model does not split the opener row from its turn, so
the 425 wait for a missing opener is covered by the receiver test only.
Readiness keeps the hook in memory, so an application restart loses it. The
durable end still closes and settles the turn after that restart.

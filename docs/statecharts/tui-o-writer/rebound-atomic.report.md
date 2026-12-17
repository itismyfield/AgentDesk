# WriterRebound: K12 durable binding publication

`src/services/tui_o/writer/rotation.rs::commit_event` applies a binding, its predecessor hop and proof, and any cursor attach or unretire through one publication. `src/services/tui_o/store/source_refresh.rs::publish_binding` is the commit point for a changed rotation: the complete intent is fsynced before any installed file changes. Before that point a reopen sees the old publication. After it a reopen installs the saved publication, even if only some files were installed. Read-only snapshots refuse that intermediate install rather than return crossed versions. A checkpoint-only update still uses one atomic replace.

```mermaid
stateDiagram-v2
    [*] --> Old: checkpoint B and hop A to B
    Old --> Prepared: plan rebind to A without changing the published files
    Prepared --> Old: interruption before the intent
    Prepared --> Committed: fsync the intent with checkpoint A and hop B to A
    Committed --> New: install while excluding snapshot readers
    Committed --> New: reopen after interruption and install the saved intent
    New --> [*]: checkpoint A and hop B to A visible together
```

TLC 1.7.4, one worker, only `WriterRebound`:

| Configuration | Result |
| --- | --- |
| `WriterReboundMixed.cfg` | RED: `AtomicRebindVisibility` fails at `SaveRebindRotation`. The hop becomes B to A while the checkpoint still names B. |
| `WriterReboundAtomic.cfg` | GREEN: 248 distinct states, 0 queued, all invariants hold. |
| `WriterReboundCurrent.cfg` | Prior logical contract unchanged: 239 distinct states, 0 queued, all invariants hold. |

The cursor installation and read-only refusal are tested separately at the writer/store entry points, before the intent, after the first installed file, and after the checkpoint replace. Operator `BoundaryResolved` and exact `clear_end` evidence remain separate authoritative inputs.

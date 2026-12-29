# Rex read lifecycle

The model covers a single target and one read at a time. A successful observation ends that read's reconnect budget. A confirmed exit ends the observation of that execution. The next execution starts detached. Paths in the tables are relative to `src/services/session_host`.

| Transition | Implementation | Evidence |
|---|---|---|
| Open, Reconnect | rex/events.rs:77–116,119–152 | Open a control WebSocket, check welcome and attach to the session. The server list needs no attachment. |
| Report | rex/events.rs:230–239,242–266 | Establish the initial root report once or take the changed root event. |
| Observe | rex/events.rs:186–239, registry.rs:345–364,632–646 | Share a process reply only within the supplied supervisor tick. Validate its start identity before consuming the report. |
| Disconnect | rex/events.rs:94–115,160–180 | Drop the failed stream including its report. Retry an interrupted reused connection once under the same deadline. |
| Fail, NextRead | rex/events.rs:41–75,94–115,279–302 | Surface an unanswered read as unavailable. A later read starts with an empty slot. |
| Forget | rex/events.rs:82–93,103–105 | Reclaim inactive entries on the next lookup after 60 seconds. Replace the connection when the socket identity changes. |
| Exit | rex/events.rs:197–205,242–270, rex/host.rs:318–333 | Observe the attached session or block ending, or an exited child. |
| Missing | rex/events.rs:143–151,279–295 | Accept an explicit missing session or block from the matching response. |

| Entry | Path |
|---|---|
| Live process, current directory, foreground, presence, creation check | traits.rs:54–65,185–205, rex/host.rs:91–100,251–264,318–333 |
| Status at an action boundary, resume records | rex/host.rs:267–306 |
| Availability and operation recovery | rex/host.rs:102–119,134–173 |
| Block inventory for idle termination | rex/host.rs:56–59,229–258 |
| OSC subscription | rex/host.rs:308–316, rex/events.rs:304–329, event_stream.rs:66–123 |

A subscription owns its stream and uses the existing event reader's reconnect schedule. The read slot's one-reconnect limit applies to individual queries. Input and close operations never enter the read retry path.

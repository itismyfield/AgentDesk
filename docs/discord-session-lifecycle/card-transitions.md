# Permission and question card transitions

```mermaid
stateDiagram-v2
    [*] --> Absent
    Absent --> Open: Permission request or eligible question, including during work
    Open --> Open: Same question across turn end, restart or updated details
    Open --> Clicked: First authorized Discord user chooses a button or menu selection
    Clicked --> Sending: Recheck authorization and claim once
    Sending --> Open: Input explicitly refused or same live hook reconnected
    Open --> Closed: Answered elsewhere, source changed or permission card unavailable
    Clicked --> Closed: Source or access changed before dispatch
    Sending --> Closed: Submitted, uncertain or no surviving hook
    Closed --> Closed: Same answered permission window, async question or uncertain delivery
    Closed --> Absent: Source retires or changes
```

| Event | Absent | Open | Clicked | Sending | Closed |
| --- | --- | --- | --- | --- | --- |
| Permission request or eligible question | Publish disabled, then enable after storage | Refresh the same question | Keep first pick | Keep claim | Retire before another question |
| Unanswered async question while working or after turn end | Open if eligible | Keep the same card | Keep first pick | Never replay | Stay closed |
| Valid human click | Ignore | Save first pick | Ignore | Ignore | Ignore |
| Unauthorized, stale or duplicate click | Ignore | Ignore | Ignore | Ignore | Ignore |
| Dispatch with matching source | Stay absent | Wait | Claim once | Never replay | Stay closed |
| Model list replaced by reasoning options | Open new question | Retire old buttons | Discard old pick | Close without replay | Retire before new card |
| Text answer, changed question, lost ownership or new session | Stay absent | Close | Close | Close without retry | Stay closed |
| Explicit refusal before input | Stay absent | Wait | Wait | Reopen with new revision | Stay closed |
| Submitted or uncertain outcome | Stay absent | Wait | Wait | Close | Stay closed |
| Recover stored card | Stay absent | Revalidate or retire | Recheck live request and human access | Reopen the same live hook for a new click or mark delivery unknown | Keep closed while the same question is pending |
| Disable buttons and retire | Stay absent | Wait | Wait | Wait | Keep the closed card for the same answered permission window, async question or uncertain delivery |

## Restarting the server

A surviving Claude hook or an unanswered official relay request can reclaim its original
message. After a server restart the card waits up to 30 seconds for the request to reappear,
including when the terminal status arrives first. A new revision invalidates older buttons. An already saved
click is checked against the current user permissions and request before dispatch.
A live Claude question resumes at the first unanswered question when the same hook returns
within 30 seconds, after a restart or a dropped connection. If it returns later on
the same server, a new card starts from the first question. If it returns later after a
restart, answer in the terminal. A Claude
hook reconnecting during an interrupted send requires a fresh click. If the message was
deleted, one worker may replace it after Discord confirms the deletion.

After a Claude hook accepts an answer, the same permission window can remain visible.
AgentDesk keeps the answered card while the session host reports that window, including
after a restart. A different request gets its own card.

A normal systemd service stop also ends AI processes in the service control group. If the
relay has ended, continue the conversation with a new request. If the server cannot verify
the execution, check the conversation before continuing.

See [how cards deliver an answer](answer-delivery.md) for provider-specific checks.

[Discord session lifecycle](../discord-session-lifecycle.md)

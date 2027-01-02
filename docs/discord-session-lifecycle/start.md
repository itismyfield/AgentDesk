# Starting a conversation

Claude Code and Codex start in official mode (ACP) unless a channel or provider selects a terminal. A new thread inherits the parent’s saved choice, even when the parent still has a live session in another mode. A choice saved in the thread takes priority. A bound terminal stays on screen. Changing the default leaves live sessions in place. The next launch uses the new default and resumes the saved conversation when available.

Use `/tuimode on` to select screen mode and `/tuimode off` to return to official mode. To change the default for one provider, set `providers.<provider>.runtime` to `tui` or remove that key to use ACP, then restart. A channel with `agents[].channels.<kind>.runtime` set to `tui` still requests screen mode. Saved chat choices take priority over both settings. The top-level `runtime` section controls timeouts separately. Windows runs local sessions in official mode.

If the CLI or adapter is missing or too old, AgentDesk keeps the input during retries. If retries run out, the channel receives a notice that the original was kept. Fix the installation before resending that input.

Claude, Codex and agy use [the agent’s default computer](../operations/agent-execution-node.md)
for new official-mode conversations unless a channel choice or output home takes precedence.
A thread can inherit its parent's mode and placement
policy. The server checks ownership and tracks delivery separately for each thread.

```mermaid
stateDiagram-v2
    [*] --> Received
    Received --> Continuing: Existing execution owner
    Received --> NeedsOfficialMode: Screen mode with a Windows default
    Received --> Assigned: New official conversation with a /node choice or agent default
    Assigned --> Waiting: Target unavailable or incompatible
    Waiting --> Assigned: Recheck placement and availability before the first start
    Assigned --> Running: Worker verifies ownership and generation
```

Changing the agent default leaves running conversations on their current computer.
A waiting first message follows the updated default. Clearing the default returns it
to the original execution site without requiring a new message.
After a screen-mode refusal, select official mode in `/tuimode` and resend the message.

[Discord session lifecycle](../discord-session-lifecycle.md)

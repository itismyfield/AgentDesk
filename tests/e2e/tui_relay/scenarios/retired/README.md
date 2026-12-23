# Retired relay scenarios

These historical manual specifications are not active tests. Footer retirement
removed E-32, E-33 and E-34 from the active scenario directory. The driver and
census scan only top-level YAML files and never select this directory.

The original definitions and manual-execution comments are retained for reference.
Do not use them as current relay acceptance evidence. See [the active execution
contract](../README.md) for current scenarios and deployment smoke scope.

T3 retires the old AgentDesk tmux cells. The suites below are historical, not
Herdr evidence:

| Scenario | Retired coverage |
| --- | --- |
| E-4, E-21 | Legacy direct-input injection and control stripping by tmux pane name. |
| E-10, E-16 | Stranded-draft drain and quiescence release as measured by the legacy writer/watcher. |
| E-12, E-14 | Explicit tmux pane death and stale tmux thread reattachment. Herdr restart continuity instead uses the exact pane and nonce in E-9/E-19. |
| E-25 | Legacy Codex rollout fixture registration. Parser coverage remains in the Codex rollout tests. |
| E-30, E-31 | Warm Codex follow-up on the tmux pane and its fallback past a stranded draft; neither is a Herdr execution-identity witness. |
| E-64, E-68 | Local control and concurrent terminal/Discord input calibrated to old named panes and the watcher log. |

Some hermetic harness tests replay these definitions as fixture data without
contacting a provider or selecting a retired scenario.

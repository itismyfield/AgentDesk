# AgentDesk module structure

The diagram groups files by responsibility. Paths inside each package are
relative to the directory in its heading. For the full source tree, see the
[architecture guide](../../ARCHITECTURE.md).

```plantuml
@startuml
!theme plain
skinparam componentStyle rectangle
skinparam packageStyle frame
skinparam defaultFontSize 11
title AgentDesk — runtime and chat modules

cloud "Discord API" as API
database "PostgreSQL" as PG
[Web dashboard] as Dashboard

package "src/" #AliceBlue {
    [main.rs] as Main
    [bootstrap.rs] as Bootstrap
    [launch.rs] as Launch
    [db/mod.rs] as DB
    [server/mod.rs] as Server
    [server/routes/mod.rs] as Routes
    [server/ws.rs] as WS
    [server/worker_registry.rs] as Workers
}

package "src/services/discord/" #LightCyan {
    [connect.rs] as Connect
    [receive.rs] as Receive
    [commands/] as Commands
    [gateway/outbound_messages.rs] as Gateway
    [outbound/delivery.rs] as Outbound
    [outbound/transport.rs] as Transport
    [answer_port/] as AnswerPort
}

package "src/services/chat/" #LemonChiffon {
    [actions/] as Actions
    [input/start/intake_turn.rs] as Intake
    [queue/input_owner/] as Owner
    [session/runtime.rs] as Session
    [prompt/mod.rs] as Prompt
    [input/start/provider_dispatch.rs] as Dispatch
    [watch/activity.rs] as Activity
    [recovery/session_reader.rs] as Recovery
    [finish/writer_completion.rs] as Finish
    [answer/agy/] as AgyAnswer
}

package "src/services/" #Honeydew {
    [turn_orchestrator.rs] as Mailbox
    [session_host/hosted_turn_launch.rs] as Hosted
    [session_host/thread_host.rs] as ThreadHost
    [session_host/hc/] as HC
    [session_host/rex/] as Rex
    [claude/hosted_turn.rs] as Claude
    [codex/hosted_turn.rs] as Codex
    [agy_acp/relay/recorded_turn.rs] as Agy
    [tui_o/writer/] as Writer
}

Main --> Bootstrap
Bootstrap --> DB
DB --> PG
Main --> Launch
Launch --> Server
Server --> Routes
Server --> WS
Server --> Workers
Dashboard --> Routes : HTTP
Dashboard --> WS
Connect --> Receive : events
API --> Receive
Commands --> Actions
Receive --> Owner
Owner --> Mailbox
Receive --> Intake
Intake --> Session
Intake --> Prompt
Intake --> Dispatch
Dispatch --> Hosted
Hosted --> Claude
Hosted --> Codex
Hosted --> HC
Hosted --> Rex
Recovery --> ThreadHost : reattachment route
Activity --> Owner : turn presence
Intake --> AgyAnswer : recorded agy turn
AgyAnswer --> Agy
AgyAnswer --> AnswerPort
Writer --> AnswerPort : ordered pieces
Writer --> Finish : completion evidence
Finish --> Mailbox : release turn
AnswerPort --> API
Gateway --> Outbound : notices and cards
Outbound --> Transport
Transport --> API
@enduml
```

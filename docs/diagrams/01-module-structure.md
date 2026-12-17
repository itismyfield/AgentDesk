# AgentDesk Module Structure

```plantuml
@startuml AgentDesk Module Structure
!theme plain
skinparam componentStyle rectangle
skinparam packageStyle frame
skinparam arrowThickness 1.5
skinparam defaultFontSize 11
skinparam packageFontSize 13
skinparam componentFontSize 11

title AgentDesk — Full Module Structure

' ============================================================
' External Systems
' ============================================================
cloud "External Systems" {
    [Discord API] as DiscordAPI #LightSkyBlue
    [GitHub API\n(gh CLI)] as GitHubAPI #LightSkyBlue
    database "Postgres\n(sqlx)" as PostgresDB #Wheat
}

' ============================================================
' Entry Point
' ============================================================
package "Entry Point" as EntryPkg #GhostWhite {
    [main.rs] as Main
    [bootstrap.rs] as Bootstrap
    [launch.rs] as Launch
    [config.rs] as Config
    [credential.rs] as Credential
}

' ============================================================
' CLI
' ============================================================
package "CLI  (src/cli/)" as CLIPkg #Lavender {
    [args.rs] as CliArgs
    [dcserver.rs] as DcServer
    [doctor.rs] as Doctor
    [init.rs] as Init
    [migrate/] as Migrate
    [discord.rs\n(send helpers)] as CliDiscord
    [client.rs\n(direct API)] as CliClient
}

' ============================================================
' Server (Axum HTTP)
' ============================================================
package "Server  (src/server/)" as ServerPkg #Honeydew {
    [mod.rs\n(Axum boot)] as ServerBoot
    [ws.rs\n(WebSocket /ws)] as WS
    [worker_registry.rs] as Workers

    package "Routes  (src/server/routes/)" as RoutesPkg #MintCream {
        [mod.rs\n(route registration)] as RouteMod
        [agents.rs / agents_crud.rs] as RAgents
        [github.rs / github_dashboard.rs] as RGithub
        [analytics.rs / stats.rs] as RAnalytics
        [settings.rs / onboarding.rs] as RSettings
        [discord.rs / messages.rs] as RDiscord
        [health_api.rs] as RHealth
        [domains/\n(access, admin, ops)] as RDomains
    }
}

' ============================================================
' Database Layer
' ============================================================
package "Database  (src/db/)" as DbPkg #OldLace {
    [mod.rs\n(Postgres pool)] as DbMod
    [agents.rs] as DbAgents
    [session_transcripts.rs] as DbTranscripts
}

' ============================================================
' Discord Service
' ============================================================
package "Discord Service  (src/services/discord/)" as DiscordPkg #AliceBlue {
    [mod.rs\n(bot state, boot)] as DiscordMod

    package "Router  (router/)" as RouterPkg {
        [message_handler.rs] as MsgHandler
        [intake_gate.rs] as IntakeGate
    }

    package "Turn Bridge  (turn_bridge/)" as TurnPkg {
        [mod.rs\n(turn lifecycle)] as TurnMod
        [retry_state.rs] as RetryState
        [memory_lifecycle.rs] as MemLife
        [context_window.rs] as CtxWindow
        [skill_usage.rs] as SkillUsage
    }

    package "Slash Commands  (commands/)" as CmdsPkg {
        [control / session] as CmdControl
        [config / model_picker] as CmdConfig
        [diagnostics / help] as CmdDiag
        [skill] as CmdSkill
        [receipt] as CmdReceipt
    }

    [turn_stop/mod.rs] as TurnStop
    [gateway.rs] as Gateway
    [discord_io.rs] as DiscordIO
    [queue_io.rs] as QueueIO
    [tmux.rs\n(session watcher)] as Tmux
    [recovery_engine.rs] as Recovery
    [session_runtime.rs] as SessRT
    [prompt_builder/] as PromptBuilder
    [shared_memory.rs] as SharedMem
    [model_catalog.rs] as ModelCat
    [health.rs\n(HealthRegistry)] as DiscHealth
    [settings.rs] as DiscSettings
    [org_schema.rs / org_writer.rs] as OrgSchema
    [agentdesk_config.rs] as AgentdeskConfig
}

' ============================================================
' Provider & Execution Services
' ============================================================
package "Providers  (src/services/)" as ProvidersPkg #Cornsilk {
    [claude.rs] as Claude
    [codex.rs] as Codex
    [gemini.rs] as Gemini
    [provider.rs\n(ProviderKind)] as Provider
    [provider_exec.rs] as ProvExec
    [session_backend.rs\n(ProcessBackend)] as SessBackend
    [tmux_wrapper.rs] as TmuxWrap
    [codex_tmux_wrapper.rs] as CodexTmuxWrap
    [process.rs] as Process
    [turn_orchestrator.rs] as TurnOrch
    [turn_lifecycle.rs] as TurnLife
    [queue.rs] as Queue
}

' ============================================================
' Support Services
' ============================================================
package "Support Services" as SupportPkg #Ivory {
    package "Memory  (services/memory/)" as MemPkg {
        [mod.rs\n(backend dispatch)] as MemMod
        [local.rs] as MemLocal
        [memento.rs] as MemMemento
        [runtime_state.rs] as MemRTState
    }

    package "Platform  (services/platform/)" as PlatPkg {
        [binary_resolver.rs] as BinRes
        [shell.rs] as Shell
        [tmux.rs] as PlatTmux
        [dump_tool.rs] as DumpTool
    }

    [api_friction/] as ApiFriction
}

' ============================================================
' GitHub Integration
' ============================================================
package "GitHub  (src/github/)" as GithubPkg #Honeydew {
    [sync.rs\n(issue sync)] as GhSync
}

' ============================================================
' Dashboard
' ============================================================
package "Dashboard  (dashboard/)" as DashPkg #Bisque {
    [React 19 + Vite + Tailwind] as DashApp
}

' ============================================================
' RELATIONSHIPS
' ============================================================

' --- Entry point flow ---
Main --> CliArgs : parse CLI
Main --> Bootstrap : initialize()
Bootstrap --> Config : load yaml
Bootstrap --> Credential : read tokens
Bootstrap --> DbMod : open DB
Main --> Launch : run(state)
Launch --> ServerBoot : start Axum

' --- Server internals ---
ServerBoot --> RouteMod : mount /api
ServerBoot --> WS : mount /ws
ServerBoot --> Workers : register workers
ServerBoot --> DashApp : serve static\n/dashboard/dist/

' --- DB -> Postgres ---
DbMod --> PostgresDB : sqlx

' --- Discord Service -> External ---
Gateway --> DiscordAPI : Serenity/Poise
DiscordIO --> DiscordAPI : send messages
MsgHandler --> TurnMod : spawn turn
TurnMod --> Claude : execute
TurnMod --> Codex : execute
TurnMod --> Gemini : execute
SessRT --> SessBackend : spawn process
SessRT --> TmuxWrap : tmux session

' --- Providers -> Platform ---
Claude --> Shell : shell commands
Codex --> CodexTmuxWrap
TmuxWrap --> PlatTmux : tmux control
Process --> Shell

' --- Turn orchestration ---
TurnOrch --> Queue : per-channel queue
TurnOrch --> TurnLife : bookkeeping

' --- GitHub ---
GhSync --> GitHubAPI : gh CLI
GhSync --> DbMod

' --- Memory backends ---
PromptBuilder --> SharedMem
MemLife --> MemMod
MemMod --> MemLocal
MemMod --> MemMemento

' --- Recovery ---
Recovery --> Tmux : restore inflight
Recovery --> TurnMod

' --- Route handlers -> services ---
RGithub --> GhSync

' --- Dashboard -> Server ---
DashApp -[#Gray]-> ServerBoot : HTTP API + /ws

' --- Legend ---
legend right
  |= Arrow |= Meaning |
  | Black | Rust module dependency |
  | <color:Gray>Gray</color> | Frontend to backend |
endlegend

@enduml
```

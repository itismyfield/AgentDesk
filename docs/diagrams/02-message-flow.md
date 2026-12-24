# Discord Message Flow — Sequence Diagram

```plantuml
@startuml
title AgentDesk: Discord Message to Agent Response Flow

skinparam sequenceArrowThickness 1.5
skinparam sequenceLifeLineBorderColor #555
skinparam participantPadding 12
skinparam boxPadding 8

actor User
participant "Discord\nGateway" as Discord
participant "Serenity\n(Poise)" as Serenity
box "Router" #F0F8FF
  participant "intake_gate\n(handle_event)" as IntakeGate
  participant "message_handler\n(handle_text_message)" as MsgHandler
end box
participant "PromptBuilder\n(build_system_prompt)" as Prompt
participant "MemoryBackend\n(recall)" as Memory
box "Turn Lifecycle" #FFF8F0
  participant "Mailbox\n(turn_orchestrator)" as Mailbox
  participant "Settlement\n(turn_finalizer)" as Settlement
end box
box "Provider Execution" #F0FFF0
  participant "Provider\n(claude/codex)" as Provider
  participant "Interactive host\nor direct process" as Backend
  participant "CLI Process\n(claude/codex)" as CLI
end box
participant "Answer writer\n(tui_o/writer)" as Writer

== 1. Message Ingestion ==

User -> Discord : Send message
Discord -> Serenity : FullEvent::Message
activate Serenity
Serenity -> IntakeGate : handle_event(ctx, event, data)
activate IntakeGate

IntakeGate -> IntakeGate : Message-ID dedup check\n(intake_dedup DashMap)
IntakeGate -> IntakeGate : Skip bot messages\n(unless allowed_bot_ids)
IntakeGate -> IntakeGate : Skip human slash commands\n(known_slash_commands)
IntakeGate -> IntakeGate : Filter @mention to other humans
IntakeGate -> IntakeGate : Auth check (token hash)

== 2. Session Setup ==

IntakeGate -> IntakeGate : auto_restore_session()\n(from DB/settings)
note right
  If no session exists:
  - resolve_workspace() from agentdesk.yaml
  - create git worktree (for threads)
  - initialize DiscordSession
end note

alt Turn already active on channel
  IntakeGate -> Mailbox : enqueue_soft_intervention()
  note right
    Message queued as Intervention
    (merge_consecutive for user msgs)
  end note
  IntakeGate --> Serenity : Ok (queued)
else No active turn
  IntakeGate -> MsgHandler : handle_text_message()
  activate MsgHandler
end

== 3. Session Restore & Host Check ==

MsgHandler -> MsgHandler : load_session_runtime_state()\n(session_id, path, memento flag)

alt The channel has no host that can take the input
  MsgHandler -> Discord : notice "the request was not started"
  MsgHandler --> IntakeGate : Ok (nothing claimed)
end

== 4. Mailbox Turn Start ==

MsgHandler -> Mailbox : claim the channel's turn\n(cancel token, owner, message id)
activate Mailbox

alt Another message won
  Mailbox --> MsgHandler : started = false
  MsgHandler -> Mailbox : queue this message
  MsgHandler --> IntakeGate : Ok (queued)
else Turn acquired
  Mailbox --> MsgHandler : started = true
  MsgHandler -> Discord : add_reaction(user_msg, hourglass)
end
deactivate Mailbox

== 5. Memory Recall ==

MsgHandler -> Memory : recall(RecallRequest)\n{provider, role_id, session_id,\n user_text, dispatch_profile}
activate Memory
Memory --> MsgHandler : RecallResponse\n{shared_knowledge, external_recall,\n longterm_catalog, warnings}
deactivate Memory

MsgHandler -> MsgHandler : build_memory_injection_plan()\n(SAK placement: system vs context)

== 6. Prompt Building ==

MsgHandler -> MsgHandler : sanitize_user_input()
MsgHandler -> MsgHandler : resolve_role_binding()\n(channel -> role/model/provider)

MsgHandler -> Prompt : build_system_prompt()
activate Prompt
note right
  Assembles:
  - Discord context (channel, user)
  - Working directory
  - Disabled tools notice
  - Skills notice
  - Role prompt (from agentdesk.yaml)
  - Shared prompt (cross-agent)
  - SAK (shared knowledge)
  - LTM catalog
  - Date context
  - Memory guidance
  - Formatting rules
  - Context compression guidance
end note
Prompt --> MsgHandler : system_prompt_owned
deactivate Prompt

MsgHandler -> MsgHandler : Build context_prompt:\n  pending_uploads\n  + reply_context\n  + followup_reminder\n  + shared_knowledge\n  + external_recall\n  + control_intent\n  + sanitized_input

== 7. Provider Hand-over ==

MsgHandler -> MsgHandler : Worktree autosync
MsgHandler -> Provider : provider_dispatch::execute()\n(blocking thread)
activate Provider

alt Interactive TUI / Herdr
  Provider -> Backend : Launch or attach to a verified host
  Backend -> CLI : Submit the prompt through the input owner
  Provider -> Settlement : Record that the input was handed over
else agy
  Provider -> Backend : Start or steer the recorded ACP session
  Backend -> CLI : Run the prompt
end

deactivate Provider

== 8. Answer Delivery ==

CLI -> CLI : Append to the native transcript
loop While the transcript grows
  Writer -> CLI : Read new transcript rows
  activate Writer
  Writer -> Writer : Record the piece in the ledger
  Writer -> Discord : Post or edit it under the delivery lease
  Writer -> Writer : Record the result
  note right
    An unknown result is settled
    from the channel history,
    not by posting again.
  end note
end

== 9. Turn End ==

Writer -> Settlement : Evidence that the input's turn ended
deactivate Writer
activate Settlement
Settlement -> Settlement : Store the receipt and the transcript (DB)
Settlement -> Mailbox : Release the turn of this exact input
activate Mailbox
deactivate Mailbox
Settlement -> Discord : remove_reaction(hourglass)
Settlement -> Memory : Memory capture\n(background task)
Settlement -> Mailbox : Let the queue start once
deactivate Settlement

== 10. Queue ==

alt The channel has queued input
  Mailbox -> MsgHandler : kickoff: next input
  note right
    The queued input starts the cycle
    again at step 3.
  end note
end

deactivate MsgHandler
deactivate IntakeGate
deactivate Serenity

@enduml
```

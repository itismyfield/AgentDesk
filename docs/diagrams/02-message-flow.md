# Discord message flow

This sequence follows a message addressed to a channel or thread. It shows
writer-owned Claude and Codex turns and the recorded agy path. See the
[outbound map](../agent-maintenance/discord-outbound-migration.md) for
interaction replies, cards and ordinary notifications.

```plantuml
@startuml
title AgentDesk — from Discord input to answer
skinparam participantPadding 10
hide footbox

actor User
participant "Discord" as Discord
participant "discord/receive.rs\nhandle_event" as Receive
participant "chat/queue/input_owner/" as Owner
participant "turn_orchestrator.rs" as Mailbox
participant "chat/input/start/" as Input
participant "session_host/\nhc or rex" as Host
participant "Claude or Codex" as CLI
participant "tui_o/writer/" as Writer
participant "chat/finish/" as Finish
participant "chat/answer/agy/" as Agy
participant "agy_acp/relay/" as Relay

User -> Discord : send a message
Discord -> Receive : message event
Receive -> Receive : check origin, destination and attachments
Receive -> Owner : admit owned input
Owner -> Mailbox : register channel or thread input

alt Busy turn
    Owner -> Owner : check whether the input can join
    alt Verified hosted join
        Owner -> Host : submit through the bound pane
        Host -> CLI : input for the running turn
    else Held input
        Owner -> Mailbox : retain pending input
    end
else New turn admitted
    Receive -> Input : intake_turn.rs\nhandle_text_message
    Input -> Input : resolve session and prepare prompt
    alt Claude or Codex
        Input -> Host : provider_dispatch.rs\nlaunch or attach
        Host -> CLI : submit after identity and readiness checks
        Input -> Input : writer_turn.rs checks submission
        CLI -> CLI : append native transcript
        loop New transcript pieces
            Writer -> CLI : read native records
            Writer -> Writer : record piece and verify delivery lease
            Writer -> Discord : post or edit
            alt Result uncertain
                Writer -> Discord : reconcile against channel history
            end
            Writer -> Writer : record delivery result
        end
        Writer -> Finish : native terminal evidence
        Finish -> Mailbox : settle the matching turn
    else Recorded agy
        Input -> Agy : prepare recorded input
        Agy -> Relay : start or resume the turn
        Relay --> Agy : observed output and terminal record
        Agy -> Agy : seal the delivery plan
        Agy -> Discord : deliver through the agy answer port
        Agy -> Mailbox : wake the queue after settlement
    end
    Mailbox -> Owner : reconsider the next eligible input
end
@enduml
```

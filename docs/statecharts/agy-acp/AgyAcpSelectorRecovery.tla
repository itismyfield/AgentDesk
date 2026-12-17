---- MODULE AgyAcpSelectorRecovery ----
EXTENDS Naturals

CONSTANTS FenceRejected, KeepQueued, IsolateReplay, InfrastructureHealthy

VARIABLES phase, turn, stored, resident, rejected, canLoad, canResume,
          method, prompts, replayPosted, crashed

vars == <<phase, turn, stored, resident, rejected, canLoad, canResume,
          method, prompts, replayPosted, crashed>>

Init ==
    /\ phase = "Setup"
    /\ turn = 1
    /\ stored = "old"
    /\ resident = "none"
    /\ rejected = FALSE
    /\ canLoad \in BOOLEAN
    /\ canResume \in BOOLEAN
    /\ method = "none"
    /\ prompts = 0
    /\ replayPosted = FALSE
    /\ crashed = FALSE

UseResident ==
    /\ phase = "Setup"
    /\ resident # "none"
    /\ phase' = "Bind"
    /\ UNCHANGED <<turn, stored, resident, rejected, canLoad, canResume,
                   method, prompts, replayPosted, crashed>>

SelectMethod ==
    /\ phase = "Setup"
    /\ resident = "none"
    /\ phase' = IF stored = "none" THEN "Create"
                 ELSE IF canLoad \/ canResume THEN "Attach" ELSE "Create"
    /\ method' = IF stored = "none" THEN "none"
                  ELSE IF canLoad THEN "load"
                  ELSE IF canResume THEN "resume" ELSE "none"
    /\ UNCHANGED <<turn, stored, resident, rejected, canLoad, canResume,
                   prompts, replayPosted, crashed>>

Attaching == phase \in {"Attach", "AttachRetry"}

Attach ==
    /\ Attaching
    /\ phase' = "Bind"
    /\ resident' = stored
    /\ replayPosted' = IF method = "load" THEN (replayPosted \/ ~IsolateReplay) ELSE replayPosted
    /\ UNCHANGED <<turn, stored, rejected, canLoad, canResume, method, prompts, crashed>>

LoadUnsupported ==
    /\ Attaching
    /\ method = "load"
    /\ phase' = IF canResume THEN "Attach" ELSE "Create"
    /\ method' = IF canResume THEN "resume" ELSE "none"
    /\ UNCHANGED <<turn, stored, resident, rejected, canLoad, canResume,
                   prompts, replayPosted, crashed>>

RejectOld ==
    /\ Attaching
    /\ stored = "old"
    /\ rejected' = TRUE
    /\ phase' = IF KeepQueued THEN "Fence" ELSE "Dropped"
    /\ UNCHANGED <<turn, stored, resident, canLoad, canResume, method,
                   prompts, replayPosted, crashed>>

RetryInternal ==
    /\ phase = "Attach"
    /\ phase' = "AttachRetry"
    /\ UNCHANGED <<turn, stored, resident, rejected, canLoad, canResume,
                   method, prompts, replayPosted, crashed>>

InternalExhausted ==
    /\ phase = "AttachRetry"
    /\ phase' = "Create"
    /\ UNCHANGED <<turn, stored, resident, rejected, canLoad, canResume,
                   method, prompts, replayPosted, crashed>>

AttachOtherError ==
    /\ Attaching
    /\ ~InfrastructureHealthy
    /\ phase' = "Stopped"
    /\ UNCHANGED <<turn, stored, resident, rejected, canLoad, canResume,
                   method, prompts, replayPosted, crashed>>

Fence ==
    /\ phase = "Fence"
    /\ phase' = "Create"
    /\ stored' = IF FenceRejected THEN "none" ELSE stored
    /\ UNCHANGED <<turn, resident, rejected, canLoad, canResume, method,
                   prompts, replayPosted, crashed>>

FenceNotOwned ==
    /\ phase = "Fence"
    /\ ~InfrastructureHealthy
    /\ phase' = "Stopped"
    /\ stored' \in {stored, "other"}
    /\ UNCHANGED <<turn, resident, rejected, canLoad, canResume, method,
                   prompts, replayPosted, crashed>>

CrashBeforeFresh ==
    /\ phase = "Create"
    /\ rejected
    /\ ~crashed
    /\ crashed' = TRUE
    /\ phase' = "Setup"
    /\ UNCHANGED <<turn, stored, resident, rejected, canLoad, canResume, method,
                   prompts, replayPosted>>

Create ==
    /\ phase = "Create"
    /\ phase' = "Bind"
    /\ resident' = "fresh"
    /\ UNCHANGED <<turn, stored, rejected, canLoad, canResume, method,
                   prompts, replayPosted, crashed>>

Bind ==
    /\ phase = "Bind"
    /\ stored' = resident
    /\ phase' = "Prompt"
    /\ UNCHANGED <<turn, resident, rejected, canLoad, canResume, method,
                   prompts, replayPosted, crashed>>

Send ==
    /\ phase = "Prompt"
    /\ prompts' = prompts + 1
    /\ phase' = "AwaitCompletion"
    /\ UNCHANGED <<turn, stored, resident, rejected, canLoad, canResume,
                   method, replayPosted, crashed>>

Complete ==
    /\ phase = "AwaitCompletion"
    /\ phase' = "Done"
    /\ UNCHANGED <<turn, stored, resident, rejected, canLoad, canResume, method,
                   prompts, replayPosted, crashed>>

NextInput ==
    /\ phase = "Done"
    /\ turn < 3
    /\ turn' = turn + 1
    /\ phase' = "Setup"
    /\ resident' = IF turn = 1 THEN "none" ELSE resident
    /\ method' = "none"
    /\ UNCHANGED <<stored, rejected, canLoad, canResume, prompts, replayPosted, crashed>>

Finish ==
    /\ phase \in {"Done", "Stopped", "Dropped"}
    /\ UNCHANGED vars

Advance == UseResident \/ SelectMethod \/ Attach \/ LoadUnsupported \/ RejectOld
           \/ RetryInternal \/ InternalExhausted \/ AttachOtherError \/ Fence \/ FenceNotOwned \/ CrashBeforeFresh \/ Create \/ Bind \/ Send
           \/ Complete \/ NextInput

Next == Advance \/ Finish

Spec == Init /\ [][Next]_vars /\ WF_vars(Advance)

FenceBeforeFresh ==
    phase \in {"Create", "Bind", "Prompt", "AwaitCompletion"} /\ rejected /\ resident # "old"
        => stored # "old"

NoRejectedSelectorReuse == rejected /\ Attaching => stored # "old"

NoReplayLeak == ~replayPosted

OnePromptPerInput ==
    prompts = IF phase \in {"AwaitCompletion", "Done"} THEN turn ELSE turn - 1

InputsEventuallyComplete == <>(phase = "Done" /\ turn = 3)
====

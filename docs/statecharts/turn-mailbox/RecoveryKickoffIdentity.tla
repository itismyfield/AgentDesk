------------------------- MODULE RecoveryKickoffIdentity -------------------------
\* One turn's mailbox ownership across a restart and its identity-guarded finalize.
\* Written against 9a12a379b93049c5849900c80795b5ddf446a65f.
\*
\* RowKind "real": the inflight row carries a Discord user message id (U = FinId = 1).
\* RowKind "zero": user_msg_id = 0 (TUI-direct, turn/deliver, injected input); the
\*   finalizer key is effective_finalizer_turn_id = injected/finalizer/synthetic id (2).
\*   src/services/discord/inflight/model.rs:1241
\* Policy "before": recovery kickoff binds optional_message_id(row.user_msg_id).
\*   src/services/discord/recovery_engine/restore_inflight/kickoff_identity.rs:20
\* Policy "after":  recovery kickoff binds the row's effective finalizer id.
\* Policy "weak":   rejected alternative, finalizer also releases a held slot whose
\*   active id is 0 (channel-scoped fallback on a guarded miss).
EXTENDS Naturals

CONSTANTS RowKind, Policy

UserId == IF RowKind = "real" THEN 1 ELSE 0
FinId == IF RowKind = "real" THEN 1 ELSE 2
OtherId == 3   \* a stale terminal of an earlier turn in the same channel

KickoffId == IF Policy = "after" THEN FinId ELSE UserId

VARIABLES phase, token, active, holder, wrong, staleDone, rejection, reservations, bodyPosted,
          followingAdmitted
vars == <<phase, token, active, holder, wrong, staleDone, rejection, reservations, bodyPosted,
          followingAdmitted>>
mailbox == <<token, active, holder>>
notice == <<rejection, reservations>>

SkipReasons == {"unknown_or_forward", "inferred_missing_fifo"}

TypeOK ==
    /\ phase \in {"idle", "live", "down", "recovered", "finished",
                  "skip-observed", "skip-settled", "skip-notice-processed"}
    /\ token \in BOOLEAN
    /\ active \in {0, 1, 2, 3}
    /\ holder \in {"none", "ours", "following"}
    /\ wrong \in BOOLEAN
    /\ staleDone \in BOOLEAN
    /\ rejection \in SkipReasons \cup {"none"}
    /\ reservations \in 0..2
    /\ bodyPosted \in BOOLEAN
    /\ followingAdmitted \in BOOLEAN

Init ==
    /\ phase = "idle"
    /\ token = FALSE
    /\ active = 0
    /\ holder = "none"
    /\ wrong = FALSE
    /\ staleDone = FALSE
    /\ rejection = "none"
    /\ reservations = 0
    /\ bodyPosted = FALSE
    /\ followingAdmitted = FALSE

\* Identity-guarded finish: active id must equal the key.
\*   src/services/turn_orchestrator/episode_identity.rs:345 (finish_turn_identity_matches)
Matches(id) == token /\ (active = id \/ (Policy = "weak" /\ active = 0))

\* Live admission binds the finalizer id (Discord message, or the TUI-direct anchor).
\*   src/services/turn_orchestrator.rs:2014, tui_prompt_relay/synthetic_start/claim/admitted.rs:121
Start ==
    /\ phase = "idle"
    /\ phase' = "live" /\ token' = TRUE /\ active' = FinId /\ holder' = "ours"
    /\ UNCHANGED <<wrong, staleDone, notice, bodyPosted, followingAdmitted>>

\* dcserver restart: mailbox actor state is in memory; the inflight row survives.
Restart ==
    /\ phase = "live"
    /\ phase' = "down" /\ token' = FALSE /\ active' = 0 /\ holder' = "none"
    /\ UNCHANGED <<wrong, staleDone, notice, bodyPosted, followingAdmitted>>

\* Pane alive: watcher reattach re-registers with the effective finalizer id.
\*   recovery_engine/runtime.rs:193,325 (mailbox_try_start_turn_unless_released) -> turn_orchestrator.rs:2014
Reattach ==
    /\ phase = "down"
    /\ rejection = "none"
    /\ phase' = "recovered" /\ token' = TRUE /\ active' = FinId /\ holder' = "ours"
    /\ UNCHANGED <<wrong, staleDone, notice, bodyPosted, followingAdmitted>>

\* Pane not alive: recovery reader kickoff on the empty slot.
\*   src/services/discord/recovery_engine/restore_inflight.rs:2245, turn_orchestrator.rs:2086
Kickoff ==
    /\ phase = "down"
    /\ rejection = "none"
    /\ phase' = "recovered" /\ token' = TRUE /\ active' = KickoffId /\ holder' = "ours"
    /\ UNCHANGED <<wrong, staleDone, notice, bodyPosted, followingAdmitted>>

\* The bridge finalizes with key effective_finalizer_turn_id.
\*   turn_bridge/post_loop_finalize.rs:686 -> turn_finalizer/episode.rs:93 -> finalize.rs:188
\*   miss: finalize.rs:254 "identity-guarded mailbox release skipped" (active printed as 0)
Finalize ==
    /\ phase \in {"live", "recovered"}
    /\ phase' = "finished"
    /\ IF Matches(FinId)
         THEN token' = FALSE /\ active' = 0 /\ holder' = "none"
         ELSE UNCHANGED <<token, active, holder>>
    /\ bodyPosted' = (phase = "recovered")
    /\ UNCHANGED <<wrong, staleDone, notice, followingAdmitted>>

\* A stale terminal of an earlier turn reaches the guarded finish once.
\*   turn_finalizer/finalize.rs:188 (mailbox_finish_turn_if_matches)
Stale ==
    /\ ~staleDone
    /\ phase \in {"live", "recovered"}
    /\ staleDone' = TRUE
    /\ IF Matches(OtherId)
         THEN /\ token' = FALSE /\ active' = 0 /\ holder' = "none"
              /\ wrong' = (holder = "ours")
         ELSE UNCHANGED <<token, active, holder, wrong>>
    /\ UNCHANGED <<phase, notice, bodyPosted, followingAdmitted>>

\* Both skip sites WARN, settle the boot mailbox, reserve the notice and clear the row.
\* See recovery-kickoff-identity.report.md for the boot entry points and branch guards.
Reject(reason) ==
    /\ phase = "down"
    /\ rejection \in {"none", reason}
    /\ phase' = "skip-observed"
    /\ rejection' = reason
    /\ UNCHANGED <<mailbox, wrong, staleDone, reservations, bodyPosted, followingAdmitted>>

RejectUnknown == Reject("unknown_or_forward")
RejectMissing == Reject("inferred_missing_fifo")

SettleRejected ==
    /\ phase = "skip-observed"
    /\ ~token
    /\ phase' = "skip-settled"
    /\ UNCHANGED <<mailbox, wrong, staleDone, notice, bodyPosted, followingAdmitted>>

\* A different turn can acquire the slot once the legacy settlement has run,
\* including while the old turn's outbox request is in flight.
AdmitFollowing ==
    /\ phase \in {"skip-settled", "skip-notice-processed"}
    /\ ~token
    /\ token' = TRUE /\ active' = OtherId /\ holder' = "following"
    /\ followingAdmitted' = TRUE
    /\ UNCHANGED <<phase, wrong, staleDone, notice, bodyPosted>>

ReserveNotice ==
    /\ phase = "skip-settled"
    /\ phase' = "skip-notice-processed"
    /\ reservations' = IF reservations = 0 THEN reservations + 1 ELSE reservations
    /\ UNCHANGED <<mailbox, wrong, staleDone, rejection, bodyPosted, followingAdmitted>>

EnqueueFailed ==
    /\ phase = "skip-settled"
    /\ phase' = "skip-notice-processed"
    /\ UNCHANGED <<mailbox, wrong, staleDone, notice, bodyPosted, followingAdmitted>>

ClearRejected ==
    /\ phase = "skip-notice-processed"
    /\ phase' = "finished"
    /\ UNCHANGED <<mailbox, wrong, staleDone, notice, bodyPosted, followingAdmitted>>

\* A repeat boot observation of the same row starts with an empty mailbox.
ObserveAgain ==
    /\ phase = "finished"
    /\ rejection # "none"
    /\ ~token
    /\ phase' = "down"
    /\ UNCHANGED <<mailbox, wrong, staleDone, notice, bodyPosted, followingAdmitted>>

Done == phase = "finished" /\ UNCHANGED vars

Recover == Reattach \/ Kickoff \/ RejectUnknown \/ RejectMissing

Next == Start \/ Restart \/ Recover \/ Finalize \/ Stale \/ Done
    \/ SettleRejected \/ AdmitFollowing \/ ReserveNotice \/ EnqueueFailed \/ ClearRejected \/ ObserveAgain

Spec == Init /\ [][Next]_vars /\ WF_vars(Start) /\ WF_vars(Recover) /\ WF_vars(Finalize)

\* A stale terminal never releases the slot our turn holds.
NoWrongRelease == ~wrong

\* The original turn eventually stops holding the mailbox.
MailboxEventuallyReleased == <>[](holder # "ours")

AtMostOneRecoveryNotice == reservations <= 1

RejectedRecoveryPostsNoBody == rejection = "none" \/ ~bodyPosted

RejectedRecoveryKeepsOtherMailbox ==
    followingAdmitted => (token /\ active = OtherId /\ holder = "following")
=============================================================================

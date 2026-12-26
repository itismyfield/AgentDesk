---- MODULE ExecutionAuthority ----
\* One O channel's execution view and its writer host under the 2 s owner refresh loop.
\* main: before #7733; fix1: #7733; fix2: same absent permit; fix3: retry skipped gateway boot.
\* nowait is a mutant that skips retirement for every host.
\* Code: runtime_bootstrap/owner_execution.rs refresh, tui_o/channel_policy.rs
\* suspend/resume/install_execution, tui_o/writer/host.rs start_managed, tui_o/ownership.rs.
EXTENDS Naturals

CONSTANTS
    ReadMode,   \* "custody" | "snapshot": execution observation only
    Fix,        \* "main" | "fix1" | "fix2" | "fix3" | "nowait"
    Role,       \* local runtime: "gateway" | "worker" | "standby"
    Lease,      \* provider lease observation: "owned" | "unknown" | "lost"
    UniqueGateway, \* exactly one same-provider Gateway registry entry
    MaxFail,    \* transient PG read failures (timeout, pool, lock timeout); PG answers after them
    MaxChange   \* owner changes in PG

Owners == {"A", "B"}
MaxGate == 1 + MaxFail + MaxChange
Gates == 1..MaxGate

VARIABLES
    pg,       \* "none" (unmanaged) | owner: what a successful read returns
    vk,       \* "none" | "ok" | "err": the channel's execution view
    error,    \* "none" | "temporary" | "changed": why a view is held
    vo, vg,   \* owner and gate of the view's permit; for "err" the retained permit, or "-"/0
    gs,       \* gate id -> "owned" | "uncertain" | "closed"
    ng,       \* gates created so far (each fresh permit gets its own gate)
    hk,       \* lifecycle: "none" | "claim" | live "lease"/"permit" | "stale" claim
    ho, hg,   \* a permit host's owner and gate; hg = 0 for the lease gate
    pc,       \* "idle" | "wait": refresh waits for the host to retire before installing
    pend,     \* the observation the waiting refresh will install
    fails, changes, boot, output, misclassified, recovered_gateway,
    postAdm, postChg, postFail \* admission and environmental counters at raw start

vars == <<pg, vk, error, vo, vg, gs, ng, hk, ho, hg, pc, pend, fails, changes, boot, output, misclassified, recovered_gateway, postAdm, postChg, postFail>>

\* gateway abstracts the current registered SharedData, active lifecycle and allowed channel.
\* Lease is the start-decision sample; a later loss keeps existing hosts under the same gate.
CanStartUnmanaged == Role = "gateway" /\ Lease = "owned"
CanRecoverUnmanaged == CanStartUnmanaged /\ UniqueGateway

\* run_bot restarts, prepare reads execution authority before either gateway or worker starts.
Init ==
    /\ pg \in {"none", "A"}
    /\ fails = 0 /\ changes = 0 /\ pc = "idle" /\ pend = "none" /\ error = "none"
    /\ vk = "none" /\ vo = "-" /\ vg = 0 /\ ng = 0
    /\ gs = [g \in Gates |-> "owned"]
    /\ hk = "none" /\ ho = "-" /\ hg = 0
    /\ boot = "restart" /\ output = "pending" /\ misclassified = FALSE
    /\ recovered_gateway = FALSE
    /\ postAdm = FALSE /\ postChg = 0 /\ postFail = 0

\* gateway spawn and worker/standby spawn_execution converge at start_managed.
\* The parts' provider lease gate is used only without a permit; Some(Ok) replaces it.
StartWriter ==
    /\ boot = "prepared" /\ vk # "err"
    /\ (vk = "ok" \/ CanStartUnmanaged)
    /\ hk' = "claim" /\ ho' = vo /\ hg' = vg /\ boot' = "running"
    /\ UNCHANGED <<pg, vk, error, vo, vg, gs, ng, pc, pend, fails, changes, output, misclassified, recovered_gateway, postAdm, postChg, postFail>>

\* boot_ownership removes a held channel before start_managed can even claim it.
StartWriterSkipsHeld ==
    /\ boot = "prepared"
    /\ (vk = "err" \/ (vk = "none" /\ ~CanStartUnmanaged))
    /\ boot' = "running"
    /\ UNCHANGED <<pg, vk, error, vo, vg, gs, ng, hk, ho, hg, pc, pend, fails, changes, output, misclassified, recovered_gateway, postAdm, postChg, postFail>>

\* Live input is admitted: no held view (cutover claim_for_placement) and a host whose gate is
\* owned accepts it (host.rs accepts).
Admitted ==
    /\ vk \in {"none", "ok"}
    /\ \/ hk = "lease"
       \/ hk = "permit" /\ gs[hg] = "owned"

\* The first Discord effect acquires a transaction custody lock even on an unmanaged channel.
FirstPostBegins ==
    /\ boot = "running" /\ output = "pending"
    /\ hk \in {"lease", "permit"}
    /\ IF hg = 0 THEN pg = "none" ELSE gs[hg] = "owned" /\ pg = ho
    /\ output' = "held"
    /\ postAdm' = Admitted /\ postChg' = changes /\ postFail' = fails
    /\ UNCHANGED <<pg, vk, error, vo, vg, gs, ng, hk, ho, hg, pc, pend, fails, changes, boot, misclassified, recovered_gateway>>

FirstPostCompletes ==
    /\ output = "held" /\ output' = "done"
    /\ UNCHANGED <<pg, vk, error, vo, vg, gs, ng, hk, ho, hg, pc, pend, fails, changes, boot, misclassified, recovered_gateway, postAdm, postChg, postFail>>

Verified == vk = "ok" \/ (vk = "err" /\ vg # 0)

\* install_execution: None removes the view; a new permit gets a fresh gate
\* (OwnershipGate::for_execution). Every caller here has already closed the old gate.
Install(obs) ==
    /\ error' = "none"
    /\ IF obs = "none"
       THEN /\ vk' = "none" /\ vo' = "-" /\ vg' = 0 /\ UNCHANGED <<gs, ng, recovered_gateway, postAdm, postChg, postFail>>
       ELSE /\ ng' = ng + 1 /\ vk' = "ok" /\ vo' = obs /\ vg' = ng + 1
            /\ gs' = [gs EXCEPT ![ng + 1] = "owned"]

Prepare ==
    /\ boot = "restart"
    /\ Install(pg) /\ boot' = "prepared"
    /\ UNCHANGED <<pg, hk, ho, hg, pc, pend, fails, changes, output, misclassified, recovered_gateway, postAdm, postChg, postFail>>

\* The first prepare read can time out before there is a writer or an output effect.
PrepareFails ==
    /\ boot = "restart" /\ fails < MaxFail
    /\ fails' = fails + 1 /\ boot' = "prepared"
    /\ vk' = "err" /\ error' = "temporary" /\ vo' = "-" /\ vg' = 0
    /\ UNCHANGED <<pg, gs, ng, hk, ho, hg, pc, pend, changes, output, misclassified, recovered_gateway, postAdm, postChg, postFail>>

\* A failed read: suspend_execution(temporary). A verified permit is kept and its gate made
\* uncertain; with no prior permit the view is held with nothing retained
\* (channel_policy.rs suspend_execution).
TickFails ==
    /\ boot = "running" /\ pc = "idle" /\ fails < MaxFail
    /\ (ReadMode = "snapshot" \/ output = "held")
    \* Custody contention is the bug, not an independent environment failure exemption.
    /\ fails' = IF ReadMode = "custody" THEN fails ELSE fails + 1
    /\ error' = "temporary"
    /\ IF Verified
       THEN /\ gs' = [gs EXCEPT ![vg] = IF @ = "closed" THEN @ ELSE "uncertain"]
            /\ vk' = "err" /\ UNCHANGED <<vo, vg, recovered_gateway, postAdm, postChg, postFail>>
       ELSE /\ vk' = "err" /\ vo' = "-" /\ vg' = 0 /\ UNCHANGED gs
    /\ UNCHANGED <<pg, ng, hk, ho, hg, pc, pend, changes, boot, output, misclassified, recovered_gateway, postAdm, postChg, postFail>>

\* resume_execution: the same tuple brings back the verified permit unless its gate was closed.
Resumable(obs) == Verified /\ obs = vo /\ gs[vg] # "closed"

\* Should the refresh install now instead of waiting for the host to retire?
\* main: only when no host claims the channel. fix1: also when the host obeys the lease gate,
\* which never retires on an execution close (ownership.rs execution_retired).
SkipWait ==
    \/ hk = "none"
    \/ Fix = "nowait"
    \/ Fix \in {"fix1", "fix2", "fix3"} /\ hk = "lease"

TickObserves ==
    /\ boot = "running" /\ pc = "idle"
    /\ (ReadMode = "snapshot" \/ output # "held")
    /\ misclassified' = (misclassified \/ (vk # "none" /\ pg = "none" /\ ~Verified /\ Fix \notin {"fix2", "fix3"}))
    /\ LET obs == pg IN
       IF obs # "none" /\ Resumable(obs)
       THEN /\ vk' = "ok" /\ error' = "none" /\ gs' = [gs EXCEPT ![vg] = "owned"]
            /\ UNCHANGED <<vo, vg, ng, pc, pend, recovered_gateway, postAdm, postChg, postFail>>
       ELSE IF Fix \in {"fix2", "fix3"} /\ obs = "none" /\ ~Verified
       THEN /\ Install(obs) /\ UNCHANGED <<pc, pend, recovered_gateway, postAdm, postChg, postFail>>
       ELSE IF vk # "none"
       \* "execution identity changed": the verified gate closes, then wait for the host.
       THEN LET closed == IF Verified THEN [gs EXCEPT ![vg] = "closed"] ELSE gs IN
            IF SkipWait
            THEN /\ error' = "none"
                 /\ IF obs = "none"
                    THEN /\ vk' = "none" /\ vo' = "-" /\ vg' = 0 /\ gs' = closed
                         /\ UNCHANGED ng
                    ELSE /\ ng' = ng + 1 /\ vk' = "ok" /\ vo' = obs /\ vg' = ng + 1
                         /\ gs' = [closed EXCEPT ![ng + 1] = "owned"]
                 /\ UNCHANGED <<pc, pend, recovered_gateway, postAdm, postChg, postFail>>
            ELSE /\ vk' = "err" /\ error' = "changed" /\ vo' = "-" /\ vg' = 0 /\ gs' = closed
                 /\ pc' = "wait" /\ pend' = obs /\ UNCHANGED ng
       ELSE /\ Install(obs) /\ UNCHANGED <<pc, pend, recovered_gateway, postAdm, postChg, postFail>>
    /\ UNCHANGED <<pg, hk, ho, hg, fails, changes, boot, output, recovered_gateway, postAdm, postChg, postFail>>

\* The bounded 3 s wait sees the claim released and installs.
WaitDone ==
    /\ pc = "wait" /\ hk = "none"
    /\ Install(pend) /\ pc' = "idle" /\ pend' = "none"
    /\ UNCHANGED <<pg, hk, ho, hg, fails, changes, boot, output, misclassified, recovered_gateway, postAdm, postChg, postFail>>

\* The wait times out with the host still claiming the channel: `continue`, view stays held.
WaitTimeout ==
    /\ pc = "wait" /\ hk # "none"
    /\ pc' = "idle" /\ pend' = "none"
    /\ UNCHANGED <<pg, vk, error, vo, vg, gs, ng, hk, ho, hg, fails, changes, boot, output, misclassified, recovered_gateway, postAdm, postChg, postFail>>

\* claim() precedes track(). During this gap hosted_under returns false although a claim exists.
TrackWriter ==
    /\ hk = "claim" /\ hk' = IF hg = 0 THEN "lease" ELSE "permit"
    /\ UNCHANGED <<pg, vk, error, vo, vg, gs, ng, ho, hg, pc, pend, fails, changes, boot, output, misclassified, recovered_gateway, postAdm, postChg, postFail>>

\* An abnormal actor join marks the claim unsettled; its Drop removes Live but keeps hosted.
\* This is a real extra event, NOT an observed fact in the supplied operational sample.
HostAbnormalExit ==
    /\ hk \in {"lease", "permit"} /\ hk' = "stale"
    /\ UNCHANGED <<pg, vk, error, vo, vg, gs, ng, ho, hg, pc, pend, fails, changes, boot, output, misclassified, recovered_gateway, postAdm, postChg, postFail>>

\* A permit host retires once its execution gate is closed (host.rs execution_retired select).
HostRetires ==
    /\ hk = "permit" /\ gs[hg] = "closed"
    /\ hk' = "none" /\ ho' = "-" /\ hg' = 0
    /\ UNCHANGED <<pg, vk, error, vo, vg, gs, ng, pc, pend, fails, changes, boot, output, misclassified, recovered_gateway, postAdm, postChg, postFail>>

\* spawn_execution after each refresh: a channel with a verified view gets a permit host.
SpawnExecution ==
    /\ boot = "running" /\ hk = "none" /\ vk = "ok"
    /\ hk' = "permit" /\ ho' = vo /\ hg' = vg
    /\ UNCHANGED <<pg, vk, error, vo, vg, gs, ng, pc, pend, fails, changes, boot, output, misclassified, recovered_gateway, postAdm, postChg, postFail>>

\* Only a current gateway with an owned lease retries a skipped unmanaged start.
\* vk=none after boot implies prepare/read succeeded; Err observations never enter this action.
ResumeGatewayWriter ==
    /\ Fix = "fix3" /\ boot = "running" /\ pc = "idle"
    /\ hk = "none" /\ vk = "none" /\ CanRecoverUnmanaged
    /\ hk' = "claim" /\ ho' = "-" /\ hg' = 0
    /\ recovered_gateway' = TRUE
    /\ UNCHANGED <<pg, vk, error, vo, vg, gs, ng, pc, pend, fails, changes, boot, output, misclassified, postAdm, postChg, postFail>>

\* PG owner rows change. A managed channel never becomes unmanaged: its routed rows remain.
PgChanges ==
    /\ boot = "running" /\ changes < MaxChange /\ output # "held"
    /\ pg' \in IF pg = "none" THEN Owners ELSE Owners \ {pg}
    /\ changes' = changes + 1
    /\ UNCHANGED <<vk, error, vo, vg, gs, ng, hk, ho, hg, pc, pend, fails, boot, output, misclassified, recovered_gateway, postAdm, postChg, postFail>>

Next ==
    \/ TickFails \/ TickObserves \/ WaitDone \/ WaitTimeout
    \/ HostRetires \/ SpawnExecution \/ PgChanges \/ TrackWriter
    \/ Prepare \/ PrepareFails \/ StartWriter \/ StartWriterSkipsHeld
    \/ ResumeGatewayWriter \/ FirstPostBegins \/ FirstPostCompletes \/ HostAbnormalExit

\* The 2 s loop keeps running; a closed permit gate retires its host; spawn_execution runs.
\* PG answering eventually is MaxFail: after it every read succeeds.
Fairness ==
    /\ WF_vars(TickObserves) /\ WF_vars(WaitDone) /\ WF_vars(WaitTimeout)
    /\ WF_vars(HostRetires) /\ WF_vars(SpawnExecution) /\ WF_vars(TrackWriter)
    /\ WF_vars(Prepare) /\ WF_vars(StartWriter) /\ WF_vars(FirstPostCompletes)
    /\ WF_vars(StartWriterSkipsHeld) /\ WF_vars(ResumeGatewayWriter)

Spec == Init /\ [][Next]_vars /\ Fairness

TypeOK ==
    /\ ReadMode \in {"custody", "snapshot"}
    /\ postAdm \in BOOLEAN /\ postChg \in 0..MaxChange /\ postFail \in 0..MaxFail
    /\ Role \in {"gateway", "worker", "standby"}
    /\ Lease \in {"owned", "unknown", "lost"}
    /\ UniqueGateway \in BOOLEAN /\ recovered_gateway \in BOOLEAN
    /\ ng \in 0..MaxGate
    /\ vk \in {"none", "ok", "err"} /\ hk \in {"none", "claim", "lease", "permit", "stale"}
    /\ error \in {"none", "temporary", "changed"}
    /\ boot \in {"restart", "prepared", "running"}
    /\ output \in {"pending", "held", "done"}
    /\ misclassified \in BOOLEAN

\* Output alone must not close admission; real failures, changes and dead hosts are separate.
OutputDelayKeepsAdmission ==
    (output = "held" /\ postAdm /\ changes = postChg /\ fails = postFail /\ hk # "stale") => Admitted

\* The output EffectGuard and owner mutations retain the same exclusive custody lock.
OutputSerializesOwner == output = "held" => changes = postChg

\* Safety: another owner's permit is installed only after the old permit host stopped.
NoForeignPermitHost ==
    (hk = "permit" /\ vk = "ok") => ho = vo

\* Role/lease are fixed for this check. Existing hosts after a lease transition are separate.
NoUnauthorizedUnmanagedHost ==
    (hk \in {"claim", "lease", "stale"} /\ hg = 0) => CanStartUnmanaged

\* A history monitor checks only the new recovery path, not ordinary gateway boot.
NoAmbiguousRecoveryStart == recovered_gateway => UniqueGateway

\* Failed observations never open admission, including the first read after boot.
TemporaryReadHolds == error = "temporary" => (vk = "err" /\ ~Admitted)

\* A successful unmanaged read must never invent an identity change. This safety rule
\* records the wrong classification even when a healthy lease host skips the wait immediately.
SameUnmanagedReadmits == ~misclassified

\* Execution authority must recover after the same identity is successfully read, even when
\* host health independently prevents input. Actual input requires an eventually live host.
IdentityUnchanged == [](changes = 0)
AuthorityResumes == IdentityUnchanged => <>[](vk \in {"none", "ok"})
ServingRuntime == CanRecoverUnmanaged \/ pg # "none"
AdmissionResumes == (IdentityUnchanged /\ [](hk # "stale") /\ []ServingRuntime) => <>[]Admitted
UnconditionalAdmissionResumes == <>[]Admitted


MoveInit ==
    /\ pg = "A" /\ changes = 0 /\ output \in {"held", "done"}
    /\ pend = [phase |-> "ready", target |-> "none", ended |-> "none",
                marker |-> TRUE, predecessor |-> pg, replies |-> 0, inputHeld |-> FALSE]
    /\ vk = "ok" /\ error = "none" /\ vo = "A" /\ vg = 0
    /\ gs = [g \in Gates |-> "owned"] /\ ng = 0
    /\ hk = "none" /\ ho = "-" /\ hg = 0 /\ pc = "idle"
    /\ fails = 0 /\ boot = "running" /\ misclassified = FALSE
    /\ recovered_gateway = FALSE /\ postAdm = FALSE /\ postChg = 0 /\ postFail = 0

MoveOther == <<vk, error, vo, vg, gs, ng, hk, ho, hg, pc, fails, boot,
                misclassified, recovered_gateway, postAdm, postChg, postFail>>

ChooseMove ==
    /\ changes < MaxChange /\ pend.phase \in {"ready", "served"}
    /\ pend' = [pend EXCEPT !.phase = "selected", !.target = CHOOSE n \in Owners : n # pg,
                             !.ended = "none", !.inputHeld = TRUE]
    /\ UNCHANGED <<pg, changes, output, MoveOther>>

FinishOldOutput ==
    /\ output = "held" /\ output' = "done"
    /\ UNCHANGED <<pg, changes, pend, MoveOther>>

ObserveMoveEnd ==
    /\ pend.phase = "selected" /\ (output = "done" \/ Fix = "moveEarly")
    /\ pend' = [pend EXCEPT !.phase = "observed",
               !.ended = IF Fix \in {"moveUnknown", "moveSkipEnd"} THEN "unknown" ELSE "confirmed"]
    /\ UNCHANGED <<pg, changes, output, MoveOther>>

CleanOldMarker ==
    /\ pend.phase = "observed" /\ pend.ended = "confirmed" /\ pend.marker
    /\ Fix # "moveMarkerFailure"
    /\ pend' = [pend EXCEPT !.marker = FALSE]
    /\ UNCHANGED <<pg, changes, output, MoveOther>>

ReleaseAndTransfer ==
    /\ pend.phase = "observed"
    /\ (pend.ended = "confirmed" \/ Fix = "moveSkipEnd")
    /\ (~pend.marker \/ Fix \in {"moveSkipEnd", "moveSkipMarker"})
    /\ (output = "done" \/ Fix = "moveEarly")
    /\ pg' = pend.target /\ changes' = changes + 1
    /\ pend' = [pend EXCEPT !.phase = "released",
                  !.predecessor = IF Fix = "moveSplit" THEN @ ELSE "none"]
    /\ UNCHANGED <<output, MoveOther>>

OpenFresh ==
    /\ pend.phase = "released" /\ pend.predecessor = "none" /\ ~pend.marker
    /\ pend' = [pend EXCEPT !.phase = "served", !.marker = TRUE, !.predecessor = pg,
                             !.replies = @ + 1, !.inputHeld = FALSE]
    /\ output' = "held"
    /\ UNCHANGED <<pg, changes, MoveOther>>

MoveNext == ChooseMove \/ FinishOldOutput \/ ObserveMoveEnd \/ CleanOldMarker \/ ReleaseAndTransfer \/ OpenFresh

MoveFairness ==
    /\ WF_vars(ChooseMove) /\ WF_vars(FinishOldOutput) /\ WF_vars(ObserveMoveEnd)
    /\ WF_vars(CleanOldMarker) /\ WF_vars(ReleaseAndTransfer) /\ WF_vars(OpenFresh)

MoveSpec == MoveInit /\ [][MoveNext]_vars /\ MoveFairness

MoveReleaseAuthorized ==
    pend.phase = "released" => pend.ended = "confirmed" /\ output = "done" /\ ~pend.marker
MoveReleaseAtomic ==
    pend.phase = "released" => pend.predecessor = "none" /\ pg = pend.target
MoveInputPreserved ==
    /\ (pend.phase \in {"selected", "observed", "released"} => pend.inputHeld)
    /\ pend.replies <= changes /\ changes - pend.replies <= 1
MoveFreshOnlyAfterTransfer ==
    pend.phase = "served" => pend.predecessor = pg /\ pend.replies = changes /\ ~pend.inputHeld
MoveReturns == <>(pend.replies = MaxChange /\ pg = "A")
MoveHeldUnknown == <>[](pend.ended = "unknown" /\ pend.inputHeld /\ pg = "A" /\ changes = 0)
MoveHeldMarker == <>[](pend.ended = "confirmed" /\ pend.marker /\ pend.inputHeld /\ pg = "A" /\ changes = 0)

====

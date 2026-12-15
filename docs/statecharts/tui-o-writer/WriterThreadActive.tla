------------------------- MODULE WriterThreadActive -------------------------
EXTENDS Naturals
\* Fix: "before" (main: a child is no O member) | "after" (complete activation).
CONSTANTS Fix, Mut
VARIABLES proc,      \* "new" | "down" | "old": the binary serving the store
          relation,  \* shared child entry: "none" | "unresolved" | "verified"
          cand,      \* child's own adoption: "none" | "held" | "late" | "pending" | "committed" | "parent"
          floor, init, tomb, tombGen,   \* durable store facts
          writer,    \* "none" | "starting" | "ready" | "stopped"
          gen,       \* child lifecycle generation; a superseding input raises it
          input,     \* the thread's newest turn: "none" | "waiting" | "posted" | "failed"
          knock,     \* a producer boundary has not classified the newest input yet
          arrived, oSent, lSent, via,
          row,       \* thread session row: "none" | "live" | "deleted"
          retire,    \* generation a retirement request targets, 0 for none
          deploy,    \* rollback attempt: "idle" | "checked" | "stopped" | "refused" | "swapped"
          booted, crashes,
          parentO,   \* the parent is an O writer channel; otherwise its threads stay Legacy's
          dormant,   \* the parent is dormant; its children inherit that reader mode
          wmode,     \* the running child writer's reader: "active" | "dormant"
          lSending,  \* a Legacy body send is claimed and not finished
          oldInput,
          bound,     \* the thread is itself a configured binding, written through its member adoption
          exec,      \* an owner refresh installed a Bound execution view over the child's adoption
          stray,     \* a second, child adoption was recorded for a configured binding
          routineCase, routineRelation, routineOwner, routinePhase,
          routinePosts, routineRestarted
vars == <<proc, relation, cand, floor, init, tomb, tombGen, writer, gen, input, knock,
          arrived, oSent, lSent, via, row, retire, deploy, booted, crashes,
          parentO, dormant, wmode, lSending, oldInput, bound, exec, stray>>
routineVars == <<routineCase, routineRelation, routineOwner, routinePhase,
                 routinePosts, routineRestarted>>
allVars == <<vars, routineVars>>
RoutineIdle == /\ routineCase = "none" /\ routineRelation = "none" /\ routineOwner = "none"
               /\ routinePhase = "none" /\ routinePosts = 0 /\ routineRestarted = FALSE

Init ==
    /\ parentO \in BOOLEAN /\ dormant \in BOOLEAN /\ (dormant => parentO)
    /\ bound \in BOOLEAN /\ (bound => (parentO /\ ~dormant /\ Fix = "after"))
    /\ proc = "new" /\ relation = "none" /\ cand = (IF bound THEN "committed" ELSE "none")
    /\ floor = bound /\ init = bound /\ tomb = FALSE /\ tombGen = 0
    /\ oldInput \in BOOLEAN /\ (oldInput => (parentO /\ ~bound))
    /\ writer = (IF bound THEN "ready" ELSE "none") /\ gen = 1 /\ knock = FALSE
    /\ input = (IF oldInput THEN "waiting" ELSE "none")
    /\ arrived = 0 /\ oSent = FALSE /\ lSent = FALSE /\ via = "none"
    /\ row = "none" /\ retire = 0 /\ deploy = "idle" /\ booted = "ok" /\ crashes = 0
    /\ wmode = "active" /\ lSending = FALSE
    /\ exec = FALSE /\ stray = FALSE

Seed == IF ~parentO THEN "legacy"
        ELSE IF Mut = "alias" THEN "parent"
        ELSE IF init THEN "committed"
        ELSE IF Mut = "pending" THEN "pending" ELSE "late"
Fixed == <<parentO, dormant, bound>>
Aux == <<exec, stray>>

\* Discord intake, dispatch, routine TUI and terminal input all reach one placement boundary.
Arrive ==
    /\ proc = "new" /\ input \in {"none", "posted", "failed", "retired"} /\ arrived < 2 /\ ~lSending
    /\ input' = "waiting" /\ knock' = TRUE /\ arrived' = arrived + 1
    /\ oSent' = FALSE /\ lSent' = FALSE /\ via' = "none" /\ row' = "live"
    /\ oldInput' = FALSE
    /\ UNCHANGED <<proc, relation, cand, floor, init, tomb, tombGen, writer, gen,
                   retire, deploy, booted, crashes, Fixed, Aux, wmode, lSending>>

\* The placement's checked parent read either records the child or holds the input itself at
\* placement, before it reaches the session, so no body exists yet to hold or lose.
Admit ==
    /\ Fix = "after" /\ proc = "new" /\ knock
    \* A configured binding is no child: the read records nothing and its member adoption stays.
    /\ stray' = (stray \/ (bound /\ Mut = "reregister"))
    /\ \/ /\ bound /\ knock' = FALSE /\ UNCHANGED <<relation, cand, input>>
       \/ /\ ~bound /\ relation = "none"
          /\ \E ok \in BOOLEAN :
                /\ relation' = IF ok THEN "verified" ELSE "unresolved"
                /\ cand' = IF ok THEN Seed ELSE "held"
                /\ knock' = ~ok
                /\ input' = IF ~ok /\ Mut = "dropHeld" THEN "lost" ELSE input
       \/ /\ ~bound /\ relation = "verified" /\ knock' = FALSE
          /\ UNCHANGED <<relation, cand, input>>
    /\ tomb' = FALSE
    /\ gen' = IF tomb \/ retire # 0 THEN gen + 1 ELSE gen
    /\ UNCHANGED <<proc, floor, init, tombGen, writer, arrived, oSent, lSent, via,
                   row, retire, deploy, booted, crashes, Fixed, wmode, lSending,
                   oldInput, exec>>

Resolve ==
    /\ Mut # "noresolve" /\ proc = "new" /\ relation = "unresolved"
    /\ relation' = "verified" /\ cand' = Seed /\ knock' = FALSE
    /\ UNCHANGED <<proc, floor, init, tomb, tombGen, writer, gen, input, arrived,
                   oSent, lSent, via, row, retire, deploy, booted, crashes, Fixed, Aux, wmode,
                   lSending, oldInput>>

ExecOwns == exec

LegacyOpen ==
    IF bound THEN stray
    ELSE /\ ~ExecOwns
         /\ \/ Fix = "before"
             \/ (~parentO /\ cand = "legacy")
             \/ (Mut = "direct" /\ relation # "none")
             \/ (Mut = "pending" /\ cand = "pending")

RetireOldInput ==
    /\ Fix = "after" /\ proc = "new" /\ oldInput /\ ~lSending
    /\ input' = "retired" /\ oldInput' = FALSE
    /\ UNCHANGED <<proc, relation, cand, floor, init, tomb, tombGen, writer, gen, knock,
                   arrived, oSent, lSent, via, row, retire, deploy, booted, crashes, Fixed,
                   Aux, wmode, lSending>>

LegacyClaim ==
    /\ proc = "new" /\ input = "waiting" /\ ~lSent /\ ~lSending /\ LegacyOpen
    /\ lSending' = TRUE
    /\ cand' = IF cand = "pending" THEN "held" ELSE cand
    /\ UNCHANGED <<proc, relation, floor, init, tomb, tombGen, writer, gen, input, knock,
                   arrived, oSent, lSent, via, row, retire, deploy, booted, crashes, Fixed, Aux,
                   wmode, oldInput>>
LegacyDone ==
    /\ proc = "new" /\ lSending
    /\ lSending' = FALSE /\ lSent' = TRUE
    /\ input' = IF input = "waiting" /\ (relation = "none" \/ cand \in {"held", "legacy"})
                 THEN "posted" ELSE input
    /\ UNCHANGED <<proc, relation, cand, floor, init, tomb, tombGen, writer, gen, knock,
                   arrived, oSent, via, row, retire, deploy, booted, crashes, Fixed, Aux, wmode,
                   oldInput>>

\* A child writer reads in its parent's mode: a dormant parent's child is never active.
StartWriter ==
    /\ proc = "new" /\ relation = "verified" /\ cand \in {"late", "committed", "parent"}
    /\ writer \in {"none", "stopped"} /\ ~tomb /\ retire = 0
    /\ writer' = "starting"
    /\ wmode' = IF dormant /\ Mut # "noInherit" THEN "dormant" ELSE "active"
    /\ UNCHANGED <<proc, relation, cand, floor, init, tomb, tombGen, gen, input, knock,
                   arrived, oSent, lSent, via, row, retire, deploy, booted, crashes, Fixed, Aux,
                   lSending, oldInput>>
PublishFloor ==
    /\ proc = "new" /\ writer = "starting" /\ ~init /\ ~floor /\ floor' = TRUE
    /\ UNCHANGED <<proc, relation, cand, init, tomb, tombGen, writer, gen, input, knock,
                   arrived, oSent, lSent, via, row, retire, deploy, booted, crashes, Fixed, Aux,
                   wmode, lSending, oldInput>>
PublishInit ==
    /\ proc = "new" /\ writer = "starting" /\ ~init /\ (floor \/ Mut = "reverse")
    /\ cand \in {"late", "parent"}
    /\ init' = TRUE /\ cand' = IF cand = "parent" THEN "parent" ELSE "committed"
    /\ UNCHANGED <<proc, relation, floor, tomb, tombGen, writer, gen, input, knock,
                   arrived, oSent, lSent, via, row, retire, deploy, booted, crashes, Fixed, Aux,
                   wmode, lSending, oldInput>>
\* A failed init keeps the floor and is a visible halt, never a silent Legacy fallback.
InitFail ==
    /\ proc = "new" /\ writer = "starting" /\ floor /\ ~init /\ cand = "late"
    /\ cand' = "held" /\ writer' = "none"
    /\ input' = IF input = "waiting" /\ ~oldInput THEN "failed" ELSE input
    /\ UNCHANGED <<proc, relation, floor, init, tomb, tombGen, gen, knock, arrived,
                   oSent, lSent, via, row, retire, deploy, booted, crashes, Fixed, Aux,
                   wmode, lSending, oldInput>>
HeldVisible ==
    /\ proc = "new" /\ relation = "verified" /\ cand = "held" /\ input = "waiting" /\ ~knock
    /\ ~lSending
    /\ input' = "failed"
    /\ UNCHANGED <<proc, relation, cand, floor, init, tomb, tombGen, writer, gen, knock,
                   arrived, oSent, lSent, via, row, retire, deploy, booted, crashes, Fixed, Aux,
                   wmode, lSending, oldInput>>
Ready ==
    /\ proc = "new" /\ writer = "starting"
    /\ \/ (init /\ cand \in {"committed", "parent"})
       \/ Mut = "readyEarly"
    /\ writer' = "ready"
    /\ UNCHANGED <<proc, relation, cand, floor, init, tomb, tombGen, gen, input, knock,
                   arrived, oSent, lSent, via, row, retire, deploy, booted, crashes, Fixed, Aux,
                   wmode, lSending, oldInput>>
Post ==
    /\ proc = "new" /\ input = "waiting" /\ ~oSent /\ ~knock /\ ~oldInput
    /\ \/ writer = "ready"
       \/ (Mut = "parentReady" /\ relation = "verified")
    /\ oSent' = TRUE /\ input' = "posted"
    /\ via' = IF writer = "ready" /\ cand # "parent" THEN "child" ELSE "parent"
    /\ UNCHANGED <<proc, relation, cand, floor, init, tomb, tombGen, writer, gen, knock,
                   arrived, lSent, row, retire, deploy, booted, crashes, Fixed, Aux,
                   wmode, lSending, oldInput>>

Down == /\ relation' = "none" /\ cand' = "none" /\ writer' = "none" /\ retire' = 0
        /\ lSending' = FALSE /\ exec' = FALSE /\ stray' = FALSE
Crash ==
    /\ proc = "new" /\ crashes < 1 /\ ~bound /\ deploy \in {"idle", "refused"}
    /\ proc' = "down" /\ crashes' = crashes + 1 /\ Down
    /\ UNCHANGED <<floor, init, tomb, tombGen, gen, input, knock, arrived, oSent, lSent,
                   via, row, deploy, booted, Fixed, wmode, oldInput>>
Boot ==
    /\ proc = "down" /\ deploy \in {"idle", "refused"} /\ proc' = "new"
    /\ relation' = IF init /\ Mut # "noBootScan" THEN "verified" ELSE "none"
    /\ cand' = IF init /\ Mut # "noBootScan" THEN "committed" ELSE "none"
    /\ knock' = (knock \/ (input = "waiting" /\ ~oldInput /\ ~init))
    /\ UNCHANGED <<floor, init, tomb, tombGen, writer, gen, input, arrived, oSent,
                   lSent, via, row, retire, deploy, booted, crashes, Fixed, Aux, wmode, lSending,
                   oldInput>>

\* A rollback to a binary without the child capability, judged before the service stops.
DeployCheck ==
    /\ deploy = "idle" /\ proc = "new"
    /\ deploy' = IF floor /\ Mut # "noguard" THEN "refused" ELSE "checked"
    /\ UNCHANGED <<proc, relation, cand, floor, init, tomb, tombGen, writer, gen, input,
                   knock, arrived, oSent, lSent, via, row, retire, booted, crashes, Fixed, Aux,
                   wmode, lSending, oldInput>>
DeployStop ==
    /\ deploy = "checked" /\ proc = "new" /\ proc' = "down" /\ deploy' = "stopped" /\ Down
    /\ UNCHANGED <<floor, init, tomb, tombGen, gen, input, knock, arrived, oSent, lSent,
                   via, row, booted, crashes, Fixed, wmode, oldInput>>
\* The floor is judged again once no writer can create it, before the binary is replaced.
DeploySwap ==
    /\ deploy = "stopped"
    /\ IF floor /\ Mut \notin {"norecheck", "noguard"}
       THEN deploy' = "refused" /\ UNCHANGED <<proc, booted>>
       ELSE /\ deploy' = "swapped" /\ proc' = "old"
            /\ booted' = IF init THEN "aborted" ELSE "ok"
    /\ UNCHANGED <<relation, cand, floor, init, tomb, tombGen, writer, gen, input, knock,
                   arrived, oSent, lSent, via, row, retire, crashes, Fixed, Aux, wmode, lSending,
                   oldInput>>

\* thread_gc deleted the exact idle row; the request names the generation it judged.
GcDelete ==
    /\ proc = "new" /\ ~bound /\ row = "live" /\ input \in {"posted", "failed"} /\ ~knock
    /\ relation = "verified" /\ parentO /\ retire = 0 /\ ~tomb
    /\ row' = "deleted" /\ retire' = gen
    /\ UNCHANGED <<proc, relation, cand, floor, init, tomb, tombGen, writer, gen, input,
                   knock, arrived, oSent, lSent, via, deploy, booted, crashes, Fixed, Aux, wmode,
                   lSending, oldInput>>
Exact == retire = gen /\ row = "deleted" /\ input # "waiting" /\ ~knock
StopWriter ==
    /\ proc = "new" /\ retire # 0 /\ Exact /\ writer \in {"starting", "ready"}
    /\ writer' = "stopped"
    /\ UNCHANGED <<proc, relation, cand, floor, init, tomb, tombGen, gen, input, knock,
                   arrived, oSent, lSent, via, row, retire, deploy, booted, crashes, Fixed, Aux,
                   wmode, lSending, oldInput>>
Retire ==
    /\ proc = "new" /\ retire # 0
    /\ \/ /\ Mut = "lateTomb" \/ (Exact /\ writer \in {"none", "stopped"})
          /\ tomb' = TRUE /\ tombGen' = retire /\ retire' = 0
       \/ /\ Mut # "lateTomb" /\ ~Exact
          /\ retire' = 0 /\ UNCHANGED <<tomb, tombGen>>
    /\ UNCHANGED <<proc, relation, cand, floor, init, writer, gen, input, knock, arrived,
                   oSent, lSent, via, row, deploy, booted, crashes, Fixed, Aux, wmode, lSending,
                   oldInput>>

\* The owner refresh installs a Bound execution view for a recorded child, over its own late or
\* committed adoption.
InstallExec ==
    /\ proc = "new" /\ relation = "verified" /\ cand \in {"late", "committed"} /\ ~bound /\ ~exec
    /\ exec' = TRUE
    /\ UNCHANGED <<proc, relation, cand, floor, init, tomb, tombGen, writer, gen, input, knock,
                   arrived, oSent, lSent, via, row, retire, deploy, booted, crashes, Fixed,
                   wmode, lSending, oldInput, stray>>
Next == Arrive \/ Admit \/ RetireOldInput \/ Resolve \/ LegacyClaim \/ LegacyDone \/ StartWriter
        \/ PublishFloor
        \/ PublishInit \/ InitFail \/ HeldVisible \/ Ready \/ Post \/ Crash \/ Boot
        \/ DeployCheck \/ DeployStop \/ DeploySwap \/ GcDelete \/ StopWriter \/ Retire
        \/ InstallExec \/ UNCHANGED vars
Spec == /\ Init /\ RoutineIdle /\ [][Next /\ UNCHANGED routineVars]_allVars
        /\ WF_vars(Admit) /\ WF_vars(Resolve) /\ WF_vars(LegacyClaim) /\ WF_vars(LegacyDone)
        /\ WF_vars(StartWriter)
        /\ WF_vars(PublishFloor) /\ WF_vars(PublishInit) /\ WF_vars(Ready) /\ WF_vars(Post)
        /\ WF_vars(HeldVisible) /\ WF_vars(RetireOldInput) /\ WF_vars(Boot) /\ WF_vars(Retire) /\ WF_vars(DeploySwap)

NoLegacyBody == lSent => ~parentO
OldInputNotReplayed == oldInput => (~oSent /\ ~lSent)
BootKeepsInit == proc = "new" /\ init /\ ~bound => relation = "verified" /\ cand \in {"committed", "parent"}
ExactlyOnce == ~(oSent /\ lSent)
OwnAuthority == cand # "parent" /\ via # "parent"
FloorBeforeInit == init => floor
ReadyNeedsInit == writer = "ready" => (init /\ cand = "committed")
OldReaderBoots == booted = "ok"
TombExact == tomb => tombGen = gen
\* An input held at placement for an unresolved child is never dropped.
NoSilentLoss == input # "lost"
InheritDormant == writer \in {"starting", "ready"} => ((wmode = "dormant") = dormant)
\* An admitted child input is posted by its own ready writer or fails visibly.
ChildInputAnswered == [](input = "waiting" => <>(input # "waiting" \/ proc = "old"))
\* An input held at placement is resolved while its process runs.
HeldResolves == [](relation = "unresolved" => <>(relation # "unresolved" \/ proc # "new"))

\* Routine terminal projection. Child registration/permit (E03, E05–08, E12–16),
\* process origin and kind (E17–22, E29–31), counted send and ACK (E34–39).
RoutineStableCases == {"eventFirst", "routineFirst", "codex", "restart"}
RoutineVerifiedCases == RoutineStableCases \cup {"commitFirst"}
RoutineContrastCases == {"committed", "blockedPermit", "unselectedTui", "unselectedLegacy",
                         "unresolved", "expectedMissing", "wrongKind", "foreignEpisode"}
RoutineCases ==
    CASE Mut \in {"routineCurrent", "routineNoRoute"} -> {"eventFirst"}
      [] Mut = "routineNoProof" -> {"foreignEpisode"}
      [] Mut = "routineNoFence" -> {"commitFirst"}
      [] Mut = "routineFalseAck" -> {"commitFirst"}
      [] Mut = "routineNoRecheck" -> {"restart"}
      [] Mut = "routineRepost" -> {"restart"}
      [] OTHER -> RoutineVerifiedCases \cup RoutineContrastCases

RoutineInit ==
    /\ routineCase \in RoutineCases
    /\ routineRelation = CASE routineCase = "unresolved" -> "unresolved"
                          [] routineCase \in {"routineFirst", "unselectedTui", "unselectedLegacy",
                                                "expectedMissing"} -> "none"
                          [] OTHER -> "verified"
    /\ routineOwner = CASE routineCase = "committed" -> "committed"
                       [] routineRelation = "verified" -> "late"
                       [] routineRelation = "unresolved" -> "held"
                       [] OTHER -> "none"
    /\ routinePhase = (IF routineCase = "routineFirst" THEN "checking" ELSE "terminal")
    /\ routinePosts = 0 /\ routineRestarted = FALSE

RoutineExpected == CASE routineCase = "expectedMissing" -> "none"
                    [] routineCase = "codex" -> "codexTui"
                    [] OTHER -> "claudeTui"
RoutineActual == CASE routineCase = "wrongKind" -> "codexTui"
                  [] Mut = "routineCurrent" \/ routineCase \in RoutineContrastCases -> "none"
                  [] OTHER -> "processBackend"
RoutineProof == routineCase \in RoutineVerifiedCases \/
                 (Mut = "routineNoProof" /\ routineCase = "foreignEpisode")
RoutineOwnerOpen ==
    /\ routineCase # "blockedPermit"
    /\ routineOwner = "late"
RoutineChecked == routineRelation = "verified" \/
                  (Mut = "routineNoRecheck" /\ routineRestarted)

\* These routes meet the pre-existing early membership and kind branches.
RoutineOriginal == CASE routineCase = "unselectedLegacy" -> "legacy"
                    [] routineCase = "unselectedTui" -> "unselectedTui"
                    [] routineCase = "unresolved" -> "reservation"
                    [] RoutineExpected = "none" -> "ownedHeld"
                    [] RoutineActual = "none" -> "unknownKind"
                    [] OTHER -> "kindMismatch"

RoutineDecision ==
    IF Mut \notin {"routineCurrent", "routineNoRoute"} /\ RoutineProof
       /\ (RoutineActual = "processBackend" \/ Mut = "routineNoProof")
    THEN IF RoutineChecked /\ RoutineOwnerOpen THEN "counted" ELSE "held"
    ELSE RoutineOriginal

RoutineCheck ==
    /\ routinePhase = "checking" /\ routineCase \in RoutineVerifiedCases
    /\ routineRelation' = "verified" /\ routineOwner' = "late"
    /\ routinePhase' = "terminal"
    /\ UNCHANGED <<routineCase, routinePosts, routineRestarted>>

RoutinePeek ==
    /\ routinePhase = "terminal"
    /\ routinePhase' = IF RoutineDecision = "counted" THEN "peeked" ELSE RoutineDecision
    /\ UNCHANGED <<routineCase, routineRelation, routineOwner, routinePosts, routineRestarted>>

\* The transport rechecks ownership after peek and counts the send through visible ACK.
RoutineClaim ==
    /\ routinePhase = "peeked"
    /\ routinePhase' = CASE RoutineDecision = "counted" -> "sending"
                        [] Mut = "routineFalseAck" -> "posted"
                        [] OTHER -> "held"
    /\ UNCHANGED <<routineCase, routineRelation, routineOwner, routinePosts, routineRestarted>>

RoutineSending == routinePhase \in {"sending", "visible"}
RoutineAdopt ==
    /\ routineOwner = "late" /\ routineCase = "commitFirst"
    /\ \/ routinePhase = "posted"
       \/ /\ (routinePhase = "peeked" \/ Mut = "routineNoFence")
          /\ (~RoutineSending \/ Mut = "routineNoFence")
    /\ routineOwner' = "committed"
    /\ UNCHANGED <<routineCase, routineRelation, routinePhase, routinePosts, routineRestarted>>

\* The same turn's durable outbox identity survives a crash after Discord visibility.
RoutineVisible ==
    /\ routinePhase = "sending" /\ routinePhase' = "visible"
    /\ routinePosts' = IF routinePosts = 0 \/ Mut = "routineRepost"
                       THEN routinePosts + 1 ELSE routinePosts
    /\ UNCHANGED <<routineCase, routineRelation, routineOwner, routineRestarted>>
RoutineAck ==
    /\ routinePhase = "visible" /\ routinePhase' = "posted"
    /\ UNCHANGED <<routineCase, routineRelation, routineOwner, routinePosts, routineRestarted>>

RoutineCrash ==
    /\ routineCase = "restart" /\ ~routineRestarted
    /\ routinePhase \in {"peeked", "sending", "visible"}
    /\ routineRestarted' = TRUE /\ routineRelation' = "none"
    /\ IF Mut = "routineNoRecheck"
       THEN /\ routineOwner' = "late" /\ routinePhase' = "terminal"
       ELSE /\ routineOwner' = "none" /\ routinePhase' = "checking"
    /\ UNCHANGED <<routineCase, routinePosts>>

RoutineNext == RoutineCheck \/ RoutinePeek \/ RoutineClaim \/ RoutineAdopt
               \/ RoutineVisible \/ RoutineAck \/ RoutineCrash \/ UNCHANGED routineVars
RoutineSpec == /\ Init /\ ~parentO /\ RoutineInit
               /\ [][RoutineNext /\ UNCHANGED vars]_allVars
               /\ WF_routineVars(RoutineCheck) /\ WF_routineVars(RoutinePeek)
               /\ WF_routineVars(RoutineClaim) /\ WF_routineVars(RoutineVisible)
               /\ WF_routineVars(RoutineAck)

RoutineExactlyOnce == routinePosts <= 1 /\ (routinePhase = "posted" => routinePosts = 1)
RoutineClaimFenced == RoutineSending =>
    (routineCase \in RoutineVerifiedCases /\ routineRelation = "verified" /\ RoutineOwnerOpen)
RoutineOtherKindsUnchanged ==
    routineCase \in RoutineContrastCases => RoutineDecision = RoutineOriginal
RoutineEventuallyPosted ==
    (routineCase \in RoutineStableCases) => <>(routinePhase = "posted")

=============================================================================

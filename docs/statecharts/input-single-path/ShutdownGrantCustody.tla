----------------------- MODULE ShutdownGrantCustody -----------------------
EXTENDS Naturals
CONSTANT Mode
VARIABLE s

Init ==
    \E caseType \in {"prior", "current", "controlled", "receipted", "nonhuman"},
         dbReady, transportReady \in BOOLEAN :
    s = [process |-> "running", inFlight |-> FALSE, queued |-> "items",
         caseType |-> caseType, dbReady |-> dbReady, transportReady |-> transportReady,
         sends |-> 0, waitingOnSignal |-> FALSE,
         deferred |-> FALSE, rolledBack |-> FALSE, terminal |-> FALSE,
         lateGrant |-> FALSE, unsettled |-> TRUE, retained |-> FALSE,
         hourglass |-> caseType # "nonhuman", notice |-> "none", posts |-> 0,
         recovered |-> FALSE, lateSend |-> FALSE, drain |-> FALSE]

Request ==
    /\ s.queued = "items" /\ ~s.inFlight
    /\ s' = [s EXCEPT !.inFlight = TRUE]

DeferredBegin ==
    /\ s.process = "running" /\ ~s.deferred /\ ~s.terminal
    /\ s' = [s EXCEPT !.process = "draining", !.deferred = TRUE,
                 !.waitingOnSignal = s.queued = "items"]

Shutdown ==
    /\ s.process \in {"running", "draining"} /\ ~s.terminal
    /\ s' = [s EXCEPT !.process = "draining", !.terminal = TRUE,
                 !.waitingOnSignal = s.queued = "items"]

Rollback ==
    /\ s.process = "draining" /\ s.deferred /\ ~s.rolledBack
    /\ (~s.terminal \/ Mode = "BeforeRollback")
    /\ s' = [s EXCEPT !.process = "running", !.rolledBack = TRUE]

Grant ==
    /\ s.queued = "items" /\ s.inFlight
    /\ (s.process # "draining" \/ Mode = "BeforeGrant")
    /\ s.process # "boot"
    /\ s' = [s EXCEPT !.queued = "granted", !.inFlight = FALSE,
                 !.lateGrant = @ \/ s.process = "draining" \/
                              (s.terminal /\ s.process = "running")]

RefuseGrant ==
    /\ s.process = "draining" /\ s.inFlight /\ Mode # "BeforeGrant"
    /\ s' = [s EXCEPT !.inFlight = FALSE]

ReturnGrant ==
    /\ s.queued = "granted"
    /\ s.process \in {"running", "draining", "successor"}
    /\ s' = [s EXCEPT !.queued =
                    IF s.process = "draining" /\ Mode # "BeforeGrant"
                    THEN "items" ELSE "handoff"]

Send ==
    /\ s.queued = "handoff" /\ s.sends = 0
    /\ s.process \in {"running", "successor"}
       \/ (s.process = "draining" /\ Mode = "BeforeSend")
    /\ s' = [s EXCEPT !.queued = "sent", !.sends = @ + 1,
                 !.lateSend = @ \/ s.process = "draining"]

RefuseSend ==
    /\ s.queued = "handoff" /\ s.process = "draining" /\ Mode # "BeforeSend"
    /\ s' = [s EXCEPT !.queued = "refused"]

Requeue ==
    /\ s.queued = "refused" /\ s.process # "boot"
    /\ s' = [s EXCEPT !.queued = "items"]

Boot ==
    /\ s.process = "draining"
    /\ s' = [s EXCEPT !.process = "boot", !.inFlight = FALSE,
                 !.queued = IF @ = "refused" /\ Mode = "BeforeDisposition" THEN "resend"
                            ELSE IF @ \in {"granted", "handoff", "refused"} THEN "items"
                            ELSE @]

Recover ==
    /\ s.process = "boot" /\ ~s.recovered
    /\ s' = [s EXCEPT !.recovered = TRUE, !.retained = s.unsettled,
                 !.drain = Mode # "BeforeDrain"]

Ready ==
    /\ s.process = "boot" /\ s.recovered
    /\ s' = [s EXCEPT !.process = "successor"]

Release ==
    /\ s.unsettled
    /\ s' = [s EXCEPT !.unsettled = FALSE, !.retained = FALSE,
                 !.drain = @ \/ s.recovered]

EnqueueNotice ==
    /\ s.recovered /\ s.retained /\ s.notice = "none"
    /\ s.caseType = "prior" /\ s.dbReady /\ Mode # "BeforeSweep"
    /\ s' = [s EXCEPT !.notice = "enqueued"]

DeliverNotice ==
    /\ s.notice = "enqueued" /\ s.posts = 0 /\ s.transportReady
    /\ s' = [s EXCEPT !.notice = "posted", !.posts = @ + 1]

Sweep ==
    /\ s.recovered /\ s.hourglass
    /\ ((~s.unsettled /\ s.drain) \/ s.notice # "none" \/ Mode = "BeforeSweep")
    /\ s' = [s EXCEPT !.hourglass = FALSE]

Next == Request \/ DeferredBegin \/ Shutdown \/ Rollback \/ Grant \/ RefuseGrant \/ ReturnGrant \/ Send \/ RefuseSend \/ Requeue
        \/ Boot \/ Recover \/ Ready \/ Release \/ EnqueueNotice
        \/ DeliverNotice \/ Sweep

Spec == Init /\ [][Next]_s /\ WF_s(Shutdown) /\ WF_s(Boot)
        /\ WF_s(Recover) /\ WF_s(Ready) /\ WF_s(Request)
        /\ WF_s(Grant) /\ WF_s(ReturnGrant) /\ WF_s(Send) /\ WF_s(Requeue) /\ WF_s(EnqueueNotice)
        /\ WF_s(DeliverNotice) /\ WF_s(Sweep)

NoLateGrant == ~s.lateGrant
NoLateSend == ~s.lateSend
BootDrainsSettledMarker == s.recovered /\ ~s.unsettled /\ s.hourglass => s.drain
NoTerminalReopen == s.terminal => s.process # "running"
WaitingRemainsItems ==
    s.process = "draining" /\ s.waitingOnSignal => s.queued = "items"
OneQueuedSend == s.sends <= 1
NativeMarkerPreserved ==
    s.unsettled /\ s.caseType # "nonhuman" /\ s.notice = "none" => s.hourglass
OneNotice == s.posts <= 1
NoticeRequiresEligible == s.notice # "none" => s.caseType = "prior"
KeepsNativeCustody == s.recovered /\ s.unsettled => s.retained

SuccessorProgress == (s.process = "successor" /\ s.queued # "sent") ~>
                     (s.queued = "sent")
RollbackProgress == (s.rolledBack /\ s.process = "running" /\ ~s.terminal /\ s.queued # "sent") ~>
                    (s.queued = "sent" \/ s.process # "running")
KeyedExplained == (s.recovered /\ s.unsettled /\ s.caseType = "prior" /\ s.dbReady) ~>
                  (~s.unsettled \/ s.notice # "none")
SettledMarkerClears == (s.recovered /\ ~s.unsettled) ~> ~s.hourglass
NoticeEventuallyVisible == (s.notice = "enqueued" /\ s.transportReady) ~>
                           (s.notice = "posted")
NoticeClearsMarker == (s.notice # "none") ~> ~s.hourglass
=============================================================================

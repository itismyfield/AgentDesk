---- MODULE HerdrRetiredRowNotice ----
\* Notice projection of HerdrRetiredRow's live end. Keys are <<execution nonce, save generation>>.
\* A Discord success and the runtime receipt are one local step. Boot recovery has its own owner.
EXTENDS Naturals
CONSTANT Mode

Keys == {<<1, 1>>, <<1, 2>>, <<2, 1>>}
NoticeShapes == {"empty-no-open", "empty-open", "posted-open"}
ParkedShapes == {"pending-no-open", "unread", "native-terminal"}
Shapes == NoticeShapes \cup ParkedShapes \cup {"pending-open", "exact-posted"}
VARIABLES key, phase, posts, recorded, restarted, failedSend, shape, durable, posted, failedSync
vars == <<key, phase, posts, recorded, restarted, failedSend, shape, durable, posted, failedSync>>
proof == <<shape, durable, posted, failedSync>>

Init ==
    /\ key = <<1, 1>> /\ phase = "bound"
    /\ posts = [k \in Keys |-> 0] /\ recorded = {}
    /\ restarted = FALSE /\ failedSend = FALSE /\ failedSync = FALSE
    /\ shape \in (IF Mode = "Target" THEN Shapes ELSE {"empty-no-open"})
    /\ durable = (IF shape = "exact-posted" THEN {key} ELSE {})
    /\ posted = (IF shape = "exact-posted" THEN {key} ELSE {})

ObserveEnd ==
    /\ phase = "bound" /\ phase' = "observed_end"
    /\ UNCHANGED <<key, posts, recorded, restarted, failedSend, proof>>

LiveTick ==
    /\ phase = "observed_end" /\ shape \notin ParkedShapes
    /\ phase' = CASE shape = "pending-open" ->
                       IF key \notin durable THEN "witness"
                       ELSE IF key \in posted THEN "settle" ELSE "post"
                  [] shape = "exact-posted" -> "settle"
                  [] OTHER -> "notice"
    /\ UNCHANGED <<key, posts, recorded, restarted, failedSend, proof>>

NoticeNext == IF shape = "empty-no-open" \/ key \in durable THEN "settle" ELSE "witness"

Publish ==
    /\ phase = "notice" /\ key \notin recorded /\ phase' = NoticeNext
    /\ posts' = [posts EXCEPT ![key] = IF @ < 2 THEN @ + 1 ELSE 2]
    /\ recorded' = IF Mode = "Target" THEN recorded \cup {key} ELSE recorded
    /\ UNCHANGED <<key, restarted, failedSend, proof>>

DeliveryFailed ==
    /\ phase = "notice" /\ key \notin recorded /\ ~failedSend
    /\ phase' = "observed_end" /\ failedSend' = TRUE
    /\ UNCHANGED <<key, posts, recorded, restarted, proof>>

UseReceipt ==
    /\ phase = "notice" /\ key \in recorded /\ phase' = NoticeNext
    /\ UNCHANGED <<key, posts, recorded, restarted, failedSend, proof>>

WitnessDurable ==
    /\ phase = "witness"
    /\ (shape = "pending-open" \/ key \in recorded)
    /\ durable' = durable \cup {key}
    /\ phase' = IF shape = "pending-open" /\ key \notin posted THEN "post" ELSE "settle"
    /\ UNCHANGED <<key, posts, recorded, restarted, failedSend, shape, posted, failedSync>>

WitnessUnsynced ==
    /\ phase = "witness" /\ ~failedSync
    /\ phase' = "observed_end" /\ failedSync' = TRUE
    /\ UNCHANGED <<key, posts, recorded, restarted, failedSend, shape, durable, posted>>

PostRemaining ==
    /\ phase = "post" /\ shape = "pending-open" /\ key \in durable
    /\ posted' = posted \cup {key} /\ phase' = "settle"
    /\ UNCHANGED <<key, posts, recorded, restarted, failedSend, shape, durable, failedSync>>

SourceChanged ==
    /\ Mode = "Target" /\ shape \notin ParkedShapes /\ phase # "ended"
    /\ shape' = "unread" /\ phase' = "observed_end"
    /\ UNCHANGED <<key, posts, recorded, restarted, failedSend, durable, posted, failedSync>>

SettleFailed ==
    /\ phase = "settle" /\ phase' = "observed_end"
    /\ UNCHANGED <<key, posts, recorded, restarted, failedSend, proof>>

SettleSucceeded ==
    /\ phase = "settle"
    /\ IF shape \in NoticeShapes
       THEN posts[key] > 0 /\ (shape = "empty-no-open" \/ key \in durable)
       ELSE key \in durable /\ key \in posted
    /\ phase' = "ended"
    /\ UNCHANGED <<key, posts, recorded, restarted, failedSend, proof>>

AdvanceSave ==
    /\ phase = "observed_end" /\ key = <<1, 1>> /\ posts[key] > 0
    /\ key' = <<1, 2>> /\ UNCHANGED <<phase, posts, recorded, restarted, failedSend, proof>>

Restart ==
    /\ ~restarted /\ phase \in {"observed_end", "notice", "witness", "post", "settle", "ended"}
    /\ restarted' = TRUE /\ recorded' = {} /\ phase' = "prior_generation"
    /\ UNCHANGED <<key, posts, failedSend, proof>>

NewActor ==
    /\ phase = "prior_generation" /\ key' = <<2, 1>> /\ phase' = "bound"
    /\ shape' = "empty-no-open"
    /\ UNCHANGED <<posts, recorded, restarted, failedSend, durable, posted, failedSync>>

Next ==
    \/ ObserveEnd \/ LiveTick \/ Publish \/ DeliveryFailed \/ UseReceipt
    \/ WitnessDurable \/ WitnessUnsynced \/ PostRemaining \/ SourceChanged
    \/ SettleFailed \/ SettleSucceeded \/ AdvanceSave \/ Restart \/ NewActor

Spec ==
    /\ Init /\ [][Next]_vars
    /\ WF_vars(LiveTick) /\ WF_vars(Publish) /\ WF_vars(UseReceipt)
    /\ WF_vars(WitnessDurable) /\ WF_vars(PostRemaining)

NoticeExactlyOnce ==
    /\ \A k \in Keys : posts[k] \in {0, 1}
    /\ phase \in {"settle", "ended"} =>
        IF shape \in NoticeShapes
        THEN posts[key] = 1 /\ (shape = "empty-no-open" \/ key \in durable)
        ELSE posts[key] = 0 /\ key \in durable /\ key \in posted

LiveNoticeProgress ==
    \A k \in Keys : (key = k /\ phase = "observed_end" /\ shape \notin ParkedShapes) ~>
        (posts[k] = 1 \/ k \in posted \/ key # k \/ shape \in ParkedShapes \/ phase = "prior_generation")
====

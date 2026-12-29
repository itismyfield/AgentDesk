-------------------------- MODULE GoalReview --------------------------
EXTENDS Naturals
VARIABLES phase, active, epoch, finish, score, streak, reviews, posts, target, userTarget, posted,
          sibling, pipeline, refused, newer
vars == <<phase,active,epoch,finish,score,streak,reviews,posts,target,userTarget,posted,
          sibling,pipeline,refused,newer>>
Init == /\ phase = "measure" /\ active = TRUE /\ epoch = 0 /\ finish = 0 /\ score = 0
        /\ streak = 0 /\ reviews = 0 /\ posts = 0 /\ target = 2 /\ userTarget = 2 /\ posted = 0
        /\ sibling = "user" /\ pipeline = 0 /\ refused = FALSE /\ newer = FALSE
Advance(p) == /\ phase' = p /\ UNCHANGED <<active,epoch,finish,target,userTarget,sibling,pipeline,newer>>
Stay(p) == /\ Advance(p) /\ UNCHANGED <<score,streak,reviews,posts,posted,refused>>
Measure == /\ phase = "measure"
           /\ \E n \in 0..2 :
               /\ score' = IF n = 0 THEN score ELSE n
               /\ streak' = IF n > score THEN 0 ELSE streak
               /\ Advance(IF finish > 0 /\ n >= target THEN "met" ELSE "ready")
           /\ UNCHANGED <<reviews,posts,posted,refused>>
Review == /\ phase = "ready" /\ Advance("owner") /\ reviews' = reviews+1
          /\ UNCHANGED <<score,streak,posts,posted,refused>>
Accept == /\ phase \in {"owner","again"} /\ finish = 0 /\ Stay("work")
More == /\ phase \in {"owner","again"} /\ streak < 2 /\ Advance("more")
        /\ streak' = streak+1 /\ UNCHANGED <<score,reviews,posts,posted,refused>>
Cancel == /\ phase = "more" /\ Stay(IF posts = 0 THEN "ask" ELSE "closed")
Other == /\ phase = "owner" /\ Stay("second")
Disagree == /\ phase = "second" /\ Stay("again")
Propose == /\ phase \in {"owner","second","again"} /\ Stay("ask")
Reject == /\ phase = "ask" /\ Advance(IF refused THEN "closed" ELSE "again")
          /\ refused' = TRUE /\ UNCHANGED <<score,streak,reviews,posts,posted>>
Ask == /\ phase = "ask" /\ Advance("user")
       /\ posted' = epoch /\ posts' = posts+1 /\ UNCHANGED <<score,reviews,streak,refused>>
Close == /\ phase = "user" /\ Stay("closed")
Keep == /\ phase = "user" /\ posted = epoch /\ Stay("more")
SiblingChoice == /\ sibling = "user" /\ sibling' = "removed"
                 /\ UNCHANGED <<phase,active,epoch,finish,score,streak,reviews,posts,target,userTarget,
                                 posted,pipeline,refused,newer>>
Reset == /\ phase # "complete" /\ phase' = "changed" /\ reviews' = 0 /\ posts' = 0
         /\ refused' = FALSE /\ UNCHANGED <<active,finish,posted,sibling,newer>>
Change == /\ Reset /\ epoch = 0 /\ epoch' = 1 /\ target' = 1 /\ userTarget' = 1
          /\ streak' = 0 /\ score' = 0 /\ UNCHANGED pipeline
Save == /\ Reset /\ pipeline = 0 /\ pipeline' = 1
        /\ UNCHANGED <<epoch,target,userTarget,score,streak>>
Recheck == /\ phase = "changed" /\ Stay("measure")
Late == /\ posted # epoch /\ UNCHANGED vars
Finish == /\ ~newer /\ phase \in {"work","more","closed","met","user"} /\ finish < 4
          /\ newer' = TRUE
          /\ UNCHANGED <<phase,active,epoch,finish,score,streak,reviews,posts,target,userTarget,posted,
                          sibling,pipeline,refused>>
ReMeasure == /\ newer /\ phase \in {"work","more","closed","met","ready"} /\ newer' = FALSE
             /\ finish' = finish+1 /\ phase' = "measure" /\ reviews' = 0 /\ posts' = 0
             /\ refused' = FALSE /\ UNCHANGED <<score,streak,target,userTarget,epoch,active,posted,sibling,pipeline>>
Complete == /\ phase = "met" /\ ~newer /\ sibling = "removed" /\ Stay("complete")
StopResume == /\ active' = ~active
              /\ UNCHANGED <<phase,epoch,finish,score,streak,reviews,posts,target,userTarget,posted,
                              sibling,pipeline,refused,newer>>
Restart == UNCHANGED vars
Next == Restart \/ StopResume \/ Late \/ Accept \/ More \/ Other \/ Disagree \/ Propose \/
    (active /\ (Measure \/ Review \/ Cancel \/ Reject \/ Ask \/ Close \/ Keep \/ SiblingChoice
                 \/ Change \/ Save \/ Recheck \/ Finish \/ ReMeasure \/ Complete))
Spec == Init /\ [][Next]_vars
NoFalseDone == phase = "complete" => finish > 0 /\ score >= target /\ score # 0 /\ ~newer /\ sibling = "removed"
Once == reviews <= 1 /\ posts <= 1
UserOnly == target = userTarget
Bound == streak <= 2
=======================================================================

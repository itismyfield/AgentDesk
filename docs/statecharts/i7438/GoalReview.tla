-------------------------- MODULE GoalReview --------------------------
EXTENDS Naturals
VARIABLES phase, active, epoch, finish, score, streak, reviews, posts, target, userTarget, posted
vars == <<phase, active, epoch, finish, score, streak, reviews, posts, target, userTarget, posted>>
Init == /\ phase = "measure" /\ active = TRUE /\ epoch = 0 /\ finish = 0 /\ score = 0
        /\ streak = 0 /\ reviews = 0 /\ posts = 0 /\ target = 2 /\ userTarget = 2 /\ posted = 0
Advance(p) == /\ phase' = p /\ UNCHANGED <<active,epoch,finish,target,userTarget>>
Stay(p) == /\ Advance(p) /\ UNCHANGED <<score,streak,reviews,posts,posted>>
Measure == /\ phase = "measure"
           /\ \E n \in 0..2 :
               /\ score' = n
               /\ streak' = IF n > score THEN 0 ELSE streak
               /\ Advance(IF finish > 0 /\ n >= target THEN "met" ELSE "ready")
           /\ UNCHANGED <<reviews,posts,posted>>
Review == /\ phase = "ready" /\ Advance("owner") /\ reviews' = reviews+1
          /\ UNCHANGED <<score,streak,posts,posted>>
Accept == /\ phase \in {"owner","again"} /\ finish = 0 /\ Stay("work")
More == /\ phase \in {"owner","again"} /\ streak < 2 /\ Advance("work")
        /\ streak' = streak+1 /\ UNCHANGED <<score,reviews,posts,posted>>
Other == /\ phase = "owner" /\ Stay("second")
Disagree == /\ phase = "second" /\ Stay("again")
Ask == /\ phase \in {"owner","second","again"} /\ Advance("user")
       /\ posted' = epoch /\ posts' = posts+1 /\ UNCHANGED <<score,reviews,streak>>
Close == /\ phase = "user" /\ Stay("closed")
Keep == /\ phase = "user" /\ posted = epoch /\ Advance("work")
        /\ streak' = 0 /\ UNCHANGED <<score,reviews,posts,posted>>
Change == /\ epoch = 0 /\ phase # "complete"
          /\ epoch' = 1 /\ target' = 1 /\ userTarget' = 1 /\ phase' = "changed"
          /\ streak' = 0 /\ reviews' = 0 /\ posts' = 0 /\ score' = 0
          /\ UNCHANGED <<active,finish,posted>>
Recheck == /\ phase = "changed" /\ Stay("measure")
Late == /\ posted # epoch /\ UNCHANGED vars
Finish == /\ phase \in {"work","closed","met"} /\ finish < 4
          /\ finish' = finish+1 /\ phase' = "measure" /\ reviews' = 0 /\ posts' = 0
          /\ UNCHANGED <<score,streak,target,userTarget,epoch,active,posted>>
Complete == /\ phase = "met" /\ Stay("complete")
StopResume == /\ active' = ~active
              /\ UNCHANGED <<phase,epoch,finish,score,streak,reviews,posts,target,userTarget,posted>>
Restart == UNCHANGED vars
Next == Restart \/ StopResume \/ Late \/
    (active /\ (Measure \/ Review \/ Accept \/ More \/ Other \/ Disagree \/ Ask \/ Close
                 \/ Keep \/ Change \/ Recheck \/ Finish \/ Complete))
Spec == Init /\ [][Next]_vars
NoFalseDone == phase = "complete" => finish > 0 /\ score >= target /\ score # 0
Once == reviews <= 1 /\ posts <= 1
UserOnly == target = userTarget
Bound == streak <= 2
=======================================================================

# Hold notice grace: a silent refusal can become eligible

A refusal with no queue notice starts the existing 180-second hold bound but leaves the notice unarmed. A later eligible refusal for the same mailbox actor and front arms the notice once. The drive wakes at the earlier of the existing hard-bound check and 10 seconds from that qualifying refusal. An earlier hard-bound check does not spend the notice before its grace elapses. Subsequent refusals neither restart the grace nor rearm a consumed notice. The hard bound still uses the first refusal timestamp.

The finite model treats a refused front as off, unarmed, counting toward grace, or sent. The non-notice hold bound and its release observation are outside the model. Delivering the front discards its notice clock. A person-facing hold still claims its notice immediately.

| Check | Result |
| --- | --- |
| After | PASS: 297 distinct states; ordering, delivery uniqueness, grace, and exactly-once notice checks hold. |
| Before | Expected RED: NoNoticeWithinGrace. |
| MutNoQueuedCheck | Expected RED: NoNoticeAfterDelivery. |
| MutKeepUnarmed (After configuration with the Fix constant overridden) | Expected RED: silent refusal followed by a qualifying refusal leaves the same front unarmed. |

The integration regression exercises the same mailbox front first refused with `owner_start_failed` and then with `LockContended`; the other front clears within the grace. The expected observation is one POST and a persisted notice claim for the front that remains queued. Rust execution was not performed.

# Herdr placed Pending recovery

Refs #8513

[HerdrSessionPlacedBefore.cfg](HerdrSessionPlacedBefore.cfg) reproduces the `PlacedProgress` violation after a Claude launch records its pane and finds no provider. [HerdrSessionPlacedFixed.cfg](HerdrSessionPlacedFixed.cfg) checks retirement, delivery of the retained front after recovery, and one notice at the retry cap. The placed actions in [HerdrSession.tla](HerdrSession.tla) preserve the row-end read across every successor. The model treats the final shell recheck and close as one action.

| Entry | Evidence and effect |
| --- | --- |
| First Claude launch | A recorded pane and `NoneYet` arm the durable `PendingUnproven` wait. |
| Claimed front after a due | Recovery rechecks the claim and nonce, the launch context, and the binding log. The host fence covers the exact endpoint and pane. After the pane and root disappear, retirement releases the wait and the original reaches the next launch. |
| User `!clear` | Clear can request the same close proof immediately. It resets the selector after retirement. |
| Boot reconciliation and a restored front | Reconciliation observes the row. The restored front can re-observe the pane and root of a close attempted before the restart. |
| Provider starts late, evidence is unreadable, the host changed, or termination is disabled | The path keeps the row and input. A capped wait can enqueue one durable notice for the channel and nonce. |

The host gate requires the nonce's labeled single-pane workspace, a lone shell, and a matching server witness. It persists the server and root evidence before the close. Ordinary Herdr termination still uses recorded provider evidence. tmux clear uses its existing host-specific proof.

`placed_unproven_pending_recovery_pg` covers categories ① and ②. It drives an actual launch that returns `NoneYet`, the original reaching one successor, a user clear, and the late provider remaining open across capped retries with a single notice.

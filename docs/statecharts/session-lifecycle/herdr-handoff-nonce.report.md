# Herdr handoff nonce judgment after a tmux switch

<!-- doc-path-refs: removed src/services/tui_prompt_dedupe/pending.rs -->
<!-- doc-path-refs: removed herdr_row_end.rs src/services/discord/recovery_engine/herdr_row_end.rs src/services/discord/recovery_engine/herdr_row_end_live.rs -->

Baseline: `94194fc65b`. Companion to [HerdrHandoffLaunch](herdr-handoff-launch.report.md):
that model abstracts the launch outcome as `AlwaysFails`; this one models what decides it.

Observed (11-14 switch): a Claude channel whose last tmux execution resumed the same
transcript has a binding log whose latest record carries the previous tmux nonce, because
the writer logs nothing for a repeat of the same source (`binding_events.rs:874-882`;
only a Herdr resume counts as a new execution, `herdr_resume.rs:41-45`). The `.spawn_nonce`
marker names the later tmux execution. The legacy branch of `current_session` read every
such difference as "another execution" and refused each start, even after that tmux ended.
A Hangul logical name also failed the pinned-close name check, so the handoff close never
ran while the tmux lived.

Rule after the change: a mismatch is refused unless the marker names a tmux execution
(`.host_kind` = tmux) whose session is proven ended. Herdr writes `.host_kind` = herdr
before its nonce (`herdr_launch.rs:495-499`) and a tmux turn is refused while `.host_kind`
names another host ([pre-T3 Claude host gate](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude/host_gate.rs#L20-L36)), so a failed Herdr create never reads as tmux.

## Entrypoint census

`git grep -n -E 'stamp_spawn_markers\(|record_(tmux|herdr)_host_marker\(|install_herdr_execution\(|cleanup_session_temp_files|register_tmux_runtime_binding|pinned_tmux::end|observe_spawn_nonce_marker' -- src`

| Path | Code | Model value / action |
|---|---|---|
| Claude TUI tmux spawn: host marker, then nonce + context | `claude/tui_session_launch.rs:86,150`; `claude.rs` | Init `marker = t1`, `hostKind = tmux` |
| Plain tmux provider spawns (nonce only) | `src/services/claude.rs` / [T3 이전 first input](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/codex/tui_session_launch/first_input.rs)의 `stamp_spawn_markers` 호출; `qwen.rs:62` (removed) | same tmux marker; admitted only while `.host_kind` is absent/tmux |
| Stat registration of the same source | `tui_prompt_dedupe/runtime_binding.rs:240-251` → `binding_events.rs:874-882` | `ResumeLogged = FALSE` (no record, `recorded = t0`) |
| Herdr create: row Pending, host marker, nonce | `herdr_launch.rs:482-499` | `Launch` success: `marker = h2`, `hostKind = herdr` |
| Herdr create failing after its markers | `herdr_launch.rs:531-548` (indeterminate / NotSent) | `Start = "failedcreate"` (`h1`, pane may run) |
| Herdr marker write failing during create | `herdr_launch.rs:495-510` (host marker at :493, nonce stamp at :497, then `retire_unsent`) | NOT_MODELED: host may be `herdr` while the nonce is missing or removed |
| Nonce write failure removes the nonce | `tmux_common/spawn_markers.rs:343-351` | NOT_MODELED: marker absent, so the judgment refuses as before |
| kill-tmux API | [T3 이전 tmux cleanup](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/dispatched_sessions/tmux_cleanup.rs#L338) | `KillTmux` (markers stay) |
| Session temp cleanup (removes `.spawn_nonce`) | [Session cleanup at baseline](https://github.com/itismyfield/AgentDesk/blob/94194fc65b814bb69746721f3ad7520c9f633336/src/services/tmux_common.rs#L1186-L1260); callers `tmux_reaper.rs` (removed; former lines 344,687), `turn_lifecycle.rs:503`, [T3 이전 tmux recreate](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/commands/tmux_recreate.rs#L59), `clear_teardown/execution_cleanup.rs`, `managed_reset.rs`, [Claude wrapper cleanup](https://github.com/itismyfield/AgentDesk/blob/94194fc65b814bb69746721f3ad7520c9f633336/src/services/claude.rs#L2605), [direct TUI cleanup](https://github.com/itismyfield/AgentDesk/blob/94194fc65b814bb69746721f3ad7520c9f633336/src/services/claude/tui_session_launch.rs#L57) | marker absent: never refused (unchanged, not modeled) |
| Input-owner handoff close | `queue_io/input_owner/claude_handoff.rs,241-258` → [T3 이전 pinned tmux](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude/session_handoff/pinned_tmux.rs#L224-L338) | `Begin`, `Close` (`CloseWorks`) |
| Launch-time close of a live tmux | `herdr_turn/handoff.rs:74-86` | covered by `Direct` only as a judgment before close |
| Binding judgment | `herdr_turn/handoff.rs:188-200,223-230` (`ended_tmux_execution`) | `Refused` |
| dcserver restart / boot census | markers, log and journal are files; the writer fold is rebuilt from the log | `Boot` (restart without cleanup) |
| Boot orphan sweep (removes stale session files when dead sessions were cleaned) | [T3 이전 restore](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/watchers/lifecycle/restore.rs#L690-L719) → [T3 이전 tmux session files](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_session_files.rs#L500) | NOT_MODELED |
| Retired row (#8146) | `herdr_launch.rs:446-453` `retired_hold::before_fresh` | not changed; Herdr-side proof |

Cancel, queue clear, Herdr Terminate, `/clear` and stop do not write `.host_kind` = tmux or
a tmux nonce, so none of them creates the accepted state. Input classification is untouched.

Scope: `Boot` is a restart that performs no file cleanup. Marker removal (boot orphan sweep, nonce
write failure) and partial marker writes are NOT_MODELED; the 9 cfg results do not cover them and
must not be read as a pass for the whole boot path.

## TLC result

Plain TLC 1.7.4 via `scripts/ci/statecharts_tlc.py --root <copy>` on macOS (openjdk 27),
nine configs, 4.6 s. Every expected violation matched.

| Config | NoCapture | Delivered |
|---|---|---|
| BeforeKilled (tmux killed, resume unlogged) | GREEN | RED |
| BeforeHangul (tmux alive, Hangul name) | GREEN | RED |
| BeforeLogged (resume logged, control) | GREEN | GREEN |
| FixedKilled | GREEN | GREEN |
| FixedHangul | GREEN | GREEN |
| FixedDirect (judged while tmux runs) | GREEN | not checked |
| FixedFailedCreate (Herdr marker, pane may run) | GREEN | not checked |
| NoHostCheck (mutant: liveness only) | RED | not checked |
| NoEndProof (mutant: host kind only) | RED | not checked |

Limits: `Direct` stands for a judgment without the close that `launched_source` runs before
using the binding, so it only exercises the mismatch branch. A failed Herdr create whose pane
has ended still refuses (Herdr-side end proof is outside this rule); its liveness is not claimed.

## Transcript identity after a host reboot (r2)

Baseline: `5726d52ca8`. Observed 11-15 (adk-dashboard cc, after the nonce fix): the nonce check
passed and `current_session` refused with `handoff transcript identity changed`. The recorded
transcript is the same file: same inode 1388511848, birth 10-31 16:51, first record naming
session `c45f2c1c…`, last write 11-04 18:57 before the 11-04 19:02 host boot. Its two records hold
dev 16777230 and 16777229 and the file now stats as 16777231: macOS gave the APFS volume another
device number at each boot. Nothing rewrote the file and no other execution wrote it.

The pin rule every Claude source already goes through (`claude_tui/source_verify.rs:226-292`,
`source_verify/renumber.rs:10-21`) treats the same inode on another device, pinned by a record
committed before this boot, whose first record still names the session, as the pinned file under
its new device. `current_session` compared `(dev, ino)` exactly. It now admits a mismatch only
when that rule returns `Verified` and the old tmux execution is proven ended
(`ended_tmux_execution`). Another inode, a first record of another session, a record from this boot
or a running/unknown old tmux still refuse.

Identity census (`git grep -n -E 'judge_pin\(|renumbered\(|under_new_device|file_identity|\(source\.dev, source\.ino\)|metadata\.ino\(\)' -- src`):

| Path | Code | Model |
|---|---|---|
| Stat registration records `(dev, ino)` | `binding_events.rs:808` | the recorded identity |
| Hook check records a verified identity | `claude_tui/source_verify.rs:332` → `judge_pin` | the recorded identity |
| Writer re-pins a renumbered verified pin | `binding_events.rs:768-784` → `renumber.rs:24` | not reached for an unverified legacy record |
| Host reboot renumbers the volume | OS (no AgentDesk code) | `Transcript = "renumbered"` |
| Handoff identity check | `herdr_turn/handoff.rs:167-183,213-217,235-251` | `IdentityOk` |
| Other pin checks (unchanged) | `tui_prompt_dedupe/pending.rs:309`, `source_verify.rs:399` | not changed |

A restart reads the same record, first record and file, so a second judgment matches the first
(`Boot` leaves `taken` and the transcript unchanged). Cancel, clear, Terminate and stop do not
write the binding record or the transcript identity.

| Config | NoCapture | OwnTranscript | Delivered |
|---|---|---|---|
| IdBeforeRenumbered (exact compare, observed refusal) | GREEN | GREEN | RED |
| IdFixedRenumbered | GREEN | GREEN | GREEN |
| IdFixedRenumberedAlive (journal closes the live tmux first) | GREEN | GREEN | GREEN |
| IdFixedRenumberedDirect (judged while tmux runs) | GREEN | GREEN | not checked |
| IdFixedRewritten / IdFixedForeign | GREEN | GREEN | not checked |
| IdNoEnd (mutant: no end proof) | RED | GREEN | not checked |
| IdNoInode / IdNoOwn (mutant: other inode / other session admitted) | GREEN | RED | not checked |

The nine earlier configs gained `Transcript = "same"` and the `OwnTranscript` invariant; their
results are unchanged. Eighteen configs, 7.6 s, every expected violation matched.
A rewritten transcript of the same session (another inode) stays refused, as the pin rule calls it
an anomaly; its input ends retained with the existing notice and its liveness is not claimed.

## Renumbered transcript of a Herdr execution (r3)

Review of r2 (P1-1): the renumbering admission required the tmux end proof, so a channel already
on Herdr (`.host_kind` = herdr) refused every start after a host reboot that renumbered its volume,
including a channel whose first switch the r2 fix let through. Nothing earlier re-pins its binding:
reconnect admits only a matching live Herdr execution, the O writer renumbers its own copy, and the
new SessionStart comes after the refused launch.

Rule after the change: the binding's execution is proven ended by the tmux proof, or by the
channel's hosted row naming that execution Retired with the same owner and nonce. The turn reaches
`launched_source` only for a Legacy, absent or Retired row (`herdr_turn.rs:260-275`), so a Bound or
Pending execution never meets this judgment.

End-evidence census (`git grep -n -E 'retire_pg\(|retire_confirmed\(|\.state = HostedState::Retired|retire_unsent\(|retire_own_(pending|unplaced)\(' -- src`):

| Writer of Retired | Precondition | Code |
|---|---|---|
| CAS from the same owner and nonce only | `plan_state_change` → `same_execution` | `db/dispatched_sessions/hosted_execution.rs:459-472,545-560` |
| Terminate | pane end read, then close | `herdr_terminate.rs:223-235,588-596` |
| Row end recovery | ended turn read | `recovery_engine/herdr_row_end.rs:488-493`, `herdr_row_end_live.rs:66-67` |
| Server replaced / root replaced | placed pane Missing or Exited | `recovery_engine/herdr_server_replaced.rs:266-288`, `herdr_terminate/root_replaced.rs:182-188,410,536,554` |
| Launch that never sent its create, unplaced resolution | no pane was created or placed | `herdr_launch.rs:588-610`, `herdr_launch/unplaced.rs:453-456`, `prepared.rs:25,53` |
| Herdr return, CLI | after `/exit` end, operator end check | [T3 이전 herdr return](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/claude/herdr_return.rs#L79-L90), `cli/herdr.rs:305-326` |
| Readers | `herdr_launch.rs:440-453` (retired hold), `host_reconcile.rs:63`, `herdr_row_end.rs:396`, `runtime_marker.rs:25`, `herdr_turn/handoff.rs` (`PriorExecution::ended`) | |

| Config | NoCapture | OwnTranscript | Delivered / DeliveredAgain |
|---|---|---|---|
| IdTmuxOnlyHerdr (r2 rule, retired Herdr execution) | GREEN | GREEN | RED Delivered |
| IdTmuxOnlyHerdrAgain (r2 rule, tmux switch then reboot) | GREEN | GREEN | RED DeliveredAgain |
| IdFixedHerdr | GREEN | GREEN | GREEN |
| IdFixedHerdrAgain / IdFixedHerdrAgainFromTmux (second reboot) | GREEN | GREEN | GREEN |
| IdFixedHerdrOther (Retired row names another nonce, h1 may run) | GREEN | GREEN | not checked |
| IdNoNonce / IdNoRetired (mutants) | RED | GREEN | not checked |

The admitted pin must be verified. A Herdr resume start logs a stat record (`binding_events.rs:876-884`
via `herdr_resume.rs:41-45`). The writer promotes it to a verified re-pin only when the pane's
verified pin names an earlier boot's device (`binding_events.rs:823-835`); a resume on the same
device leaves the pin unverified. The r4 section below covers that case.

All earlier configs gained `Again = FALSE`; their results are unchanged. Twenty-six configs,
`--jobs 1`, 36.7 s, every expected violation matched.

## Unverified start of a retired Herdr resume (r4)

Review of r3 (P1-1): a normal Herdr resume on an unchanged device leaves only its own SessionStart
stat, so after its execution ends (host reboot or not) `current_session` finds no verified pin, the
legacy branch refuses a hook record, and every start fails with "no verified durable binding"
before the r3 renumbering rule runs. On base `5726d52ca8` nothing on the normal path wrote a
verified record later. Main since `1c4742af92` (#8184) pins that stat from the execution's own
same-session hook (`claude_source.rs` `promote_registered`), so new executions that got a prompt
hook are verified; records logged before it, or of an execution that ended before such a hook,
still need the recovery below.
Observed 11-15 16:2x (read only): channel `claude-tui-2-e2e` has this shape
(latest seq 294, own resume start of nonce `8be5…`, unverified; its row names that nonce Retired).

Rule after the change: with no verified pin, the latest record is pinned now when all hold: a
`session_start` record with cause Resume and its own nonce; that execution's launch context names a
resume of the recorded session on this pane and channel; the spawn marker still names that nonce;
the row names that nonce of this owner Retired; and the recorded file, opened once, passes
`judge_pin` (same inode, its own first record, a device renumbered only for an earlier boot's
record) and the path still names it. The pin goes through `record_verified`, as a hook check does.
Anything else refuses as before. The r3 identity rule then runs on the new pin.

Binding-record census (`git grep -n -E 'record_verified\(|record_source\(|record_reclaim\(' -- src`):

| Writer | Verified | Code | Model |
|---|---|---|---|
| Herdr resume's own SessionStart | stat, unless it re-pins a renumbered verified pin | `observation_ingress/resume_start.rs:27-49` → `binding_events.rs:823-835,876-884` | `Launch` sets `verified = FALSE` |
| Turn completion registration | stat, unchanged for the same source and nonce | `herdr_turn/first_input.rs:288` | no step |
| Hook continuation check | verified, only for a proposal | `runtime_binding/claude_source.rs:254` | not on the normal resume path |
| Reclaim | verified, only past another session's Pending | `runtime_binding/claude_source.rs` (`reclaim`) | not modeled |
| Same-session launch promotion (main `1c4742af92`) | verified, the execution's own stat proven by its prompt hook | `runtime_binding/claude_source.rs` (`promote_registered`) | `Verified = TRUE` start; not required by the recovery |
| Reconnect / restore | verified (`Record::Exact`, `Record::Verified`) | `tui_prompt_relay/herdr_source.rs:318`, `tui_prompt_dedupe/pending.rs:672,694` | live listed execution only; its Bound row never reaches this judgment |
| Recovery pin (new) | verified | `herdr_turn/handoff.rs` (`pin_retired_resume`) | `PinOk` with `PinPolicy = "fixed"` |

Restart and reboot: a dcserver restart of a live execution keeps it Bound, so the judgment is not
reached. After a host reboot recovery retires the row and the next start pins the file under its
new device; the new execution then logs its own stat start, which the next reboot recovers the same
way (`PinFixedAgain`). Cancel, clear, Terminate and stop neither read nor write the recovery pin;
they see a verified record of the same source and nonce, as after a hook check.

The r3 mutant `IdNoRetired` skipped the nonce check too. It now drops only the Retired state, checked
from a live row of the same nonce (`herdrlive`); the other-nonce start stays refused under it.

| Config | NoCapture | OwnTranscript | Delivered / DeliveredAgain |
|---|---|---|---|
| PinBeforeResumed (no recovery, retired unverified start) | GREEN | GREEN | RED Delivered |
| PinBeforeAgainFromTmux (no recovery, tmux switch then reboot) | GREEN | GREEN | RED DeliveredAgain |
| PinFixedResumed / PinFixedResumedSame (renumbered / same device) | GREEN | GREEN | GREEN |
| PinFixedAgain (two reboots) | GREEN | GREEN | GREEN |
| PinFixedLive / PinFixedOther / PinFixedForeign | GREEN | GREEN | not checked |
| RecNoRetired / RecNoNonce (mutants) | RED | GREEN | not checked |
| IdFixedHerdrLive / IdNoRetired (mutant, same nonce live) | GREEN / RED | GREEN | not checked |
| IdNoRetiredOther (mutant, other nonce) | GREEN | GREEN | not checked |

Earlier configs gained `Verified = TRUE` and `PinPolicy = "fixed"`; their results are unchanged.
Thirty-eight configs, `--jobs 1`, 71.2 s, every expected violation matched.

After main `d40c06eb47` merged, the model is unchanged: the same-session promotion only makes a
start's record verified earlier, which `Verified = TRUE` already covers, and the recovery still
covers records without it. The Herdr reboot test now refuses another execution's Retired row at the
identity check (its pin is verified) instead of the pin check; both rest on the missing end proof.
## Legacy tmux end proof after a host reboot (#8905)

A `Legacy` row can have no `.host_kind` file even when the tmux probe proves
the named session ended. The earlier reboot rule required a `tmux` marker,
so it refused a transcript whose device alone had changed. A proven reboot
transcript can now use the absent marker together with the `Legacy` row and
the ended probe. An explicit Herdr marker still requires its own retired row.

`Transcript = "renumbered"` represents the same path, inode, and first-record
session from a pre-boot binding. Before launching, the resolved transcript
must match that verified file and still reach O's stored read offset. The
binding has no recorded birth time or file size.

`ResumeSameTranscript` requires delivery on that transcript from a queued
request with the legacy end evidence. Both configurations use
`ResumeLogged = TRUE`, so the last tmux resume nonce matches the binding.
`IdLegacyRebootBefore` expects a liveness violation. `IdLegacyRebootFixed`
expects all enabled rules to hold. When the last resume goes unlogged and
leaves a different nonce, the absent marker cannot prove tmux ownership at
the earlier nonce check, so that combination remains outside the guarantee.

## A resume whose provider exits before SessionStart (#8521)

`Start = "deadresume"` starts like `killed` (tmux ended, `tmux` marker, renumbered transcript), but
every resume's provider exits at once ("can't be resumed"). The failed execution h2 rewrites the
marker, the host kind and the row (Retired h2), and the owner retries the same input.

Before the fix the next judgment has no end proof: the marker names h2, the host kind is `herdr`
and the Retired row names h2, not the binding's execution. Every retry is refused with
`handoff transcript identity changed`, and even without that refusal the same session would be
resumed forever. The fix adds two rules:

- `SuccessorRetired`: a Retired row whose own launch resumed the recorded session proves the
  binding's execution ended, since that launch was only made after it ended.
- `Stale`: the next install counts a Retired never-started resume of the same session in the
  original's resume plan (`resume_remaining`), whether or not the SessionStart wait saw the exit;
  a started execution in between resets it. When the second such row is observed the launch skips
  selection and starts fresh, and the channel is told once after the fresh pane is created.

`ResumeOrFresh` asks that the input is eventually delivered, and that a fresh delivery was told.

| Config | Mutant | `ResumeOrFresh` |
|---|---|---|
| DeadBefore | neither rule | RED |
| DeadNoSuccessor | no `SuccessorRetired` | RED |
| DeadNoFresh | no `Stale` | RED |
| DeadWaitCount | counts only exits the wait saw | RED |
| DeadFixed | none | GREEN |

Earlier configs never set `succ` or `deaths`, so their results are unchanged.

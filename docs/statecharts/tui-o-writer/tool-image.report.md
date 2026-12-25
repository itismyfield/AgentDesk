# Tool-image attachments: at-most-once posting

Code: `2cb1b1dd95`. Model: `ToolImagePost.tla`, 13 configs, expected results in
`expected/tui-o-writer/ToolImagePost.tsv`.

The writer posts a new tool image at most once, using ordinary ledger rows. The turn-span and
obligation ledger and its `ToolImage` model were removed in #9307. Replay still accepts the old
`tool_image` rows and ignores their content.

## #7651 PostgreSQL outage and revoked authority

`Post` keeps two outcomes apart. PostgreSQL unavailable before the request records `NotSent`:
the attempt does not count and the image is sent again after 30 seconds, also after a restart.
An exclusion such as `output_expired` recorded while it waits ends it. A revoked output
owner (`Withheld`) records `Unresolved` and the image is not sent again. Before #7651 the code
reported both as `Withheld` (`o_writer_io.rs`, `deliver/prepared.rs`). An upload answered with
429 still ends as `Unresolved`.

## #8964 same-turn user uploads

The writer no longer compares upload hashes. `materialize::is_channel_upload` judges the path a
Claude `Read` or Codex `view_image` call opened, and the call id carries that verdict to its
result. The turn and hash preconditions below describe the model, not the current writer.

`ToolImagePostUserUpload.cfg` checks `UserUploadPostZero`, `UserUploadCommit` and
`UploadAttribution` alongside `SameHashOnce` and `RestartRepostZero`. The input contains
a renamed copy, a new image, a result after a replacement input, a result after idle,
and a result from a replacement source. A restart can rederive any retained prefix.
An uploaded image leaves the delivery queue without adding an attempt. The result
keeps its original commit item. The model treats channel and full-hash validation as
the precondition for the `u` row.

Writer paths below are relative to `src/services/tui_o/writer/`.

| Model transition | Code coordinates |
|---|---|
| `Init` | `actor/publishing.rs:32`, `actor/fresh_resume.rs`, `pieces.rs:97` |
| `Restart`, `Flip` | `actor/publishing.rs:197`, `actor/fresh_resume.rs`, `rotation/missing_park.rs:6`. Binary rollback uses the model's earlier commit rule. |
| `Open` | `deliver.rs:228`, `deliver/prepared.rs:58` |
| `Capture` | `rotation/retained_capture.rs:74`, `src/services/tui_o/store/spool.rs:549` |
| `OldCommit` | `pieces.rs:273`, `pieces.rs:582`, `deliver.rs:471`. The earlier-binary variant derives with image delivery disabled. |
| `Settle` | `deliver.rs:692`, `deliver/prepared.rs:58` |
| `Derive` | `rotation/owe.rs:125`, `pieces.rs:273`, `pieces.rs:406`, `pieces.rs:582`, `pieces.rs:638`, `pieces.rs:657` |
| `Filter`, `Refilter` | `rotation/readers.rs:326`, `replay.rs:17`, `actor.rs:435`, [removed owed L153](https://github.com/itismyfield/AgentDesk/blob/3ff3cd9e3c346ed1bbde46b285a226433c966f71/src/services/tui_o/writer/owed.rs#L153) |
| `DeliverCommit` | `pieces.rs:591`, `deliver.rs:471` |
| `DeliverBody` | `deliver.rs:480`, `deliver.rs:499` |
| `DeliverSkip` | `deliver/prepared.rs:39`, [removed owed L343](https://github.com/itismyfield/AgentDesk/blob/3ff3cd9e3c346ed1bbde46b285a226433c966f71/src/services/tui_o/writer/owed.rs#L343), [removed owed L373](https://github.com/itismyfield/AgentDesk/blob/3ff3cd9e3c346ed1bbde46b285a226433c966f71/src/services/tui_o/writer/owed.rs#L373) |
| `Mark` | `deliver.rs:554`, `deliver/prepared.rs:31` |
| `Send` | `deliver.rs:564`, `deliver.rs:578` |
| `Land` | `deliver.rs:682`, `deliver/prepared.rs:74` |
| `Finish` | `actor.rs:546`, [removed owed L373](https://github.com/itismyfield/AgentDesk/blob/3ff3cd9e3c346ed1bbde46b285a226433c966f71/src/services/tui_o/writer/owed.rs#L373), [removed owed L285](https://github.com/itismyfield/AgentDesk/blob/3ff3cd9e3c346ed1bbde46b285a226433c966f71/src/services/tui_o/writer/owed.rs#L285) |

| Entry point | Corresponding input, derivation or delivery path |
|---|---|
| Channel upload | `src/services/cluster/attachment_transfer/materialize.rs:175` writes the channel and SHA-256 into the temporary filename. Retained copies enter at `src/services/discord/router/message_handler/attachments/busy_inject.rs:17` and use `src/services/cluster/attachment_transfer/materialize.rs:25`. `is_channel_upload` recognizes both locations. |
| Claude user row and Codex user response item | `src/services/tui_o/shadow/identity.rs:224` and `src/services/tui_o/shadow/identity.rs:293` feed `pieces.rs:406`. |
| Tool call and result | `pieces.rs:294` reads image bytes through `tool_images.rs:67`, `pieces.rs:325` relates a call to the active input, and `pieces.rs:582` derives the image and result disposition. |
| Live capture and newly owed source boundary | `rotation/retained_capture.rs:112`, `rotation/claude_boundary.rs:61`, `rotation/claude_boundary.rs:130` and `rotation/codex_fresh.rs:245` enter `rotation/owe.rs:45`. |
| Retained replay | `rotation/missing_park.rs:6` enters `rotation/owe.rs:61`. Both paths call `rotation/owe.rs:125`. `actor.rs:564` retains the live input evidence until the turn or its pending delivery settles. |
| New prompt, native start, named idle, physical end and source change | `pieces.rs:406`, `pieces.rs:236` and `pieces.rs:201`. |
| Plain and verified queues | `actor.rs:472` and [removed owed L301](https://github.com/itismyfield/AgentDesk/blob/3ff3cd9e3c346ed1bbde46b285a226433c966f71/src/services/tui_o/writer/owed.rs#L301) both reach `deliver.rs:447` and then `deliver/prepared.rs:39`. |

The temporary materializer places the bundle identity's channel in the filename. A file in
this channel's upload directory or temporary bundle is an upload whatever bytes the tool returns.
The verified configuration exercises
skip and commit after restart while a fresh image can wait for its delivery permit.

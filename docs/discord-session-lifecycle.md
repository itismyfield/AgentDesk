# Discord Session Lifecycle

A Discord conversation can span multiple turns and sessions. Start with the action you want to take or the state you see. A turn can be `blocked` even when Discord shows no buttons.

## Conversations and sessions

- [Starting a conversation](discord-session-lifecycle/start.md) covers mode selection, thread inheritance and which computer runs the session.
- [Stopping a turn or ending a session](discord-session-lifecycle/end.md) covers cancellation, resets, idle cleanup and alerts.
- [Disconnecting an external session](discord-session-lifecycle/end.md#disconnecting-an-external-session) explains when you can bind the conversation to another thread.

## Turn state

- [Discord typing](discord-session-lifecycle/typing.md) explains when the indicator starts and stops.
- [Turn state signals](discord-session-lifecycle/turn-state.md) compare screen and official modes by provider and record [what the live check covered](discord-session-lifecycle/turn-state.md#what-the-live-check-covered).

## Where to answer

- [Prompt cards](discord-session-lifecycle/prompt-cards.md#where-to-answer) list which questions and permissions you can answer in Discord and which require the terminal.
- [Screen menus](discord-session-lifecycle/screen-menus.md) cover model changes, usage limits and safeguard pauses.
- [How cards deliver an answer](discord-session-lifecycle/answer-delivery.md) explains what each provider receives and how permission checks work.
- [Permission and question card transitions](discord-session-lifecycle/card-transitions.md) show when buttons close or reopen, including [after a server restart](discord-session-lifecycle/card-transitions.md#restarting-the-server).

# Discord command policy

`/help` is open to every user and shows only the number of Mutating commands. The other commands check authorization; `/find` also requires the bot owner or a dashboard user; `/allowall` also checks that the caller is the bot owner.

| Risk | Permission contract |
| --- | --- |
| ReadOnly | Existing authorized users; `/help` needs no authorization |
| Mutating | Existing authorized users; not globally owner-only |
| CredentialSystem | Bot owner; no additional explicit-enable requirement |

## Agent text commands

Agents cannot run slash commands, so three session controls stay as plain
messages, mainly for the command bot that agent-to-agent sends post as:

- `!clear` runs the `/clear` handler.
- `!restart` runs the `/restart` handler.
- `!stop` runs the native stop path `/stop` shares.

A message is a text command only when its first word, after an optional leading
bot mention, is exactly one of these names. `!clear` must also be the whole
message; with any text after it, the message is ordinary chat. The other `!`
commands were removed; a message whose first word is a removed name gets a
one-line answer, naming the slash command to use instead if there is one, and
runs nothing. Any other `!` text is ordinary chat.

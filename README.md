# AgentDesk

AgentDesk connects Discord to AI coding tools on your computer so you can give an agent work and read its reply in the same conversation.

<img src="docs/assets/task-reply.gif" width="676" alt="In a Discord thread, someone asks for a picnic plan for four in English. Claude replies with what to pack and where to sit.">

It is for people who already use Claude Code, Codex, or Antigravity and want to
reach them away from the terminal, including from a phone. The tools keep
running on your own computer, with your sign-in and your files. You can leave
an agent working, answer when it needs you, and check later what ran.

- [Give work in Discord](#give-work-and-read-the-reply) and read the reply there.
- [Answer an agent’s question](#answer-when-an-agent-needs-you) with a button.
- [Schedule recurring work](#schedule-recurring-work) for an agent.
- [Check what ran](#check-what-ran) in the dashboard.
- [Let a project carry tasks through](#let-a-project-carry-tasks-through), from
  building to merging.
- [Use buttons, menus, and charts](#see-more-than-text) in Discord cards.
- [Use more than one computer](#use-more-than-one-computer), and optionally
  [voice calls or an outside AI](#optional-connections).

Ready to try it? Go to [Quick Start](#quick-start).

## What you can do

### Give work and read the reply

Write to an agent in its Discord channel, and its answer arrives in the same
conversation. Each agent can have its own role and workspace. Use `/stop` in
the conversation to ask the agent to stop.

Use `/model` to switch from Claude to Codex and continue the conversation
without repeating your request.

<img src="docs/assets/switch-ai.gif" width="480" alt="Claude suggests three picnic snacks. After the user selects GPT-6.3-Astra, Codex picks cheese and crackers from Claude’s list and explains why.">

When one agent hands work to another, a card in the original thread shows
the progress and the result.

<img src="docs/assets/delegated-progress.gif" width="640" alt="A card tracks a request for five things to pack for a picnic, then turns green and shows part of the packing list.">

### Answer when an agent needs you

When an agent needs a decision, it asks with a short list of choices. Answer in
Discord or the dashboard; the agent can then read which one you chose.

<img src="docs/assets/decision.gif" width="320" alt="A person opens a waiting question on the Decisions page, selects Mountains, presses Choose this, and the page shows Answer recorded.">

*The web dashboard, opened in a phone-width browser window.*

### Schedule recurring work

Give a routine a schedule, an agent, and a script that supplies the request. At
the set time the request goes to the agent’s channel, and the agent replies
there.

<img src="docs/assets/routine-narrow.gif" width="320" alt="A person creates a Water break routine for 6:17 AM on the Routines page. At 6:17 the agent’s conversation shows a folded Scheduled line, then the agent’s reply to take a break and drink a glass of water.">

*The web dashboard, opened in a phone-width browser window. Waiting time is shortened.*

### Check what ran

The dashboard keeps each routine’s run history: when it ran, whether it
succeeded, and what it returned.

<img src="docs/assets/dashboard-history-narrow.gif" width="320" alt="A person opens the Sample checklist routine on the Routines page and scrolls to its run history, where five runs are marked Succeeded.">

*The web dashboard, opened in a phone-width browser window.*

### Let a project carry tasks through

Add your tasks to a project, and it moves each one through the stages you
choose, such as build, review, and merge. Add an approval stage to be asked
before a task continues, or leave it out. Merging uses a tool you supply. See
the [projects guide](docs/projects.md).

<img src="docs/assets/project-wide.gif" width="800" alt="On a project board, a task to show a due date on each to-do moves from To start through Plan, Build, Review, and Merge to Done.">

*The web dashboard, with idle moments shortened.*

### See more than text

Agents can post cards with buttons, menus, and charts in the conversation. Press
a button or pick from a menu, and the agent gets your choice.
Interactive card labels and status messages appear in Korean by default.

<img src="docs/assets/card-press.gif" width="600" alt="Below a picnic budget chart, someone picks Lake over Forest and presses Choose this. The status changes from sending to sent, and the agent suggests setting a time and packing the food.">

See the [Discord cards guide](docs/discord-cards.md).

### Use more than one computer

Join another computer as a runner and choose where a channel’s agent works with
`/node`. Each computer uses its own AI sign-in and workspace. Start with
[node roles](docs/operations/node-terminology.md), then
[add a device](docs/operations/cluster-node-observability.md#adding-a-device).

### Optional connections

Both are off by default and run as separate programs from a source checkout.

- **Voice calls:** talk to an assistant in a Discord voice channel and have it
  pass work to your agents. It sends call text to Google services to answer
  and speak. Read the [voice guide](sidecars/voice/README.md) (Korean) first.
- **An outside AI:** let a Gemini custom app you approve hand work to the agents
  you list and read the results. Nothing starts until you press Start in
  Discord. See the [mailbox guide](sidecars/remote-agent-mailbox/README.md).

## Quick Start

You’ll need a running PostgreSQL server, a Discord server where you can invite
bots, and at least one supported AI tool. Sign in to the tool on the computer
where it will run, using the same OS account that will run AgentDesk. Use a
dedicated account or workspace with only the files the agent needs: hosted
Claude sessions can run without local permission prompts, and a workspace
folder alone does not limit what the OS account can access.

Prepare an empty database for a **new** installation and a database user that
can create tables there. AgentDesk creates its tables on startup. The installer
does not install PostgreSQL or create a database. Never point a trial install
at a database another AgentDesk already uses.

If AgentDesk is already installed, don’t run a fresh install to fix a missing
reply. Open its dashboard or use the [setup recovery guide](docs/onboarding.md)
with the existing configuration.

### One-Click Install (macOS)

On macOS, a fresh install reads the database connection from
`AGENTDESK_INSTALL_DATABASE_URL`. Use the form
`postgres://user:password@host:port/dbname` with no URL options.
Percent-encode special characters in the username, password, and database name.
If a config already exists, the installer keeps it and uses its saved settings.

To enter the URL privately in Bash or zsh, run the following, paste the URL at
the prompt, and press Return. The value is not echoed or put in shell history.

```sh
printf 'PostgreSQL URL: '; IFS= read -rs AGENTDESK_INSTALL_DATABASE_URL; printf '\n'
```

Run the installer:

```sh
(set -o pipefail; curl -fsSL https://raw.githubusercontent.com/itismyfield/AgentDesk/main/scripts/install.sh | AGENTDESK_INSTALL_DATABASE_URL="$AGENTDESK_INSTALL_DATABASE_URL" bash)
```

Unset the variable afterward with `unset AGENTDESK_INSTALL_DATABASE_URL`.
The installer starts a per-user service and opens the local dashboard once the
server is ready. To use Claude Code or Codex,
[install their connection programs](docs/native-installation.md#install-the-claude-and-codex-connection-programs)
with Node.js 22 or later. Then continue at [Connect your bot](#connect-your-bot).

### Windows and Linux Native Runtime

**Linux (x86_64).** Use a new or empty installation directory. Run:

```sh
(set -o pipefail; curl -fsSL https://raw.githubusercontent.com/itismyfield/AgentDesk/main/scripts/install.sh | bash)
```

The installer verifies and extracts the release. It does **not** configure or
start the service. Run the printed command to change into the installation
directory and set the runtime root.

**Windows (x86_64).** Download `agentdesk-windows-x86_64.zip` and
`checksums.txt` from the same [release](https://github.com/itismyfield/AgentDesk/releases/latest).
[Verify the ZIP in PowerShell](docs/native-installation.md#verify-a-windows-archive)
before extracting it. From the directory containing the verified ZIP, run:

```powershell
Expand-Archive -LiteralPath .\agentdesk-windows-x86_64.zip -DestinationPath .\AgentDesk-package
```

Open the extracted directory containing both `agentdesk.exe` and `dashboard`.
Set the runtime root for that PowerShell session:

```powershell
$env:AGENTDESK_ROOT_DIR = $PWD.Path
```

**Claude Code or Codex, on either system:** from that directory,
[install their connection programs](docs/native-installation.md#install-the-claude-and-codex-connection-programs).
They need Node.js 22 or later.

**After extraction, on either system:** follow
[Start the dashboard from an archive](docs/native-installation.md#start-the-dashboard-from-an-archive)
to set up the database connection and open the first screen. To complete setup
without a browser instead, run `./agentdesk guide onboarding` on Linux or
`.\agentdesk.exe guide onboarding` on Windows. The [onboarding guide](docs/onboarding.md)
covers private input, service registration, and returning to an unfinished setup.

### Build from Source

If your platform has no matching archive, see the
[native installation guide](docs/native-installation.md#source-builds) for
requirements and the [release build instructions](docs/ci/release-packaging.md#build-and-inspect).
A failed download or checksum check is **not** a reason to run the archive.

## Connect your bot

1. In the [Discord Developer Portal](https://discord.com/developers/applications),
   create a separate application and bot for the **command bot** and for each
   AI tool you’re connecting. The command bot coordinates agents; the provider
   bot is the one you talk to. The notification bot is optional.
2. Enable **Message Content Intent** on each bot’s **Bot** tab so it can read
   messages. Copy each token into its matching field on the local setup
   screen. Never paste bot tokens or database passwords into a Discord message.
3. Validate the tokens and use the invite links to add the bots to the Discord
   server you intend to use. Review the requested permissions: the command bot
   invite requests Administrator so it can create channels and manage bot
   permissions. Use only a server where you intend to grant that access.
4. On the AI verification screen, check that the selected tool is installed
   and signed in. If it isn’t ready, follow the displayed step and check again.
   If setup asks you to choose a terminal engine, see the
   [session host guide](docs/agent-maintenance/session-hosts.md#choose-an-engine).

## Choose an agent

Select the roles you want from a preset or add a custom agent. Next, choose
your Discord server and select an existing channel or request a new one for
the agent. Review the owner and channel choices before saving. The owner has
administrative access: use your own Discord user ID if you set one.

Follow any service restart prompt so the running server picks up the bot
settings. If you closed setup early, use **Resume setup** on the dashboard
home page rather than creating the bots again. A saved draft is not yet a
running agent: finish setup and any requested restart before sending a task.

To add another agent after
installation, use the separate [agent setup guide](docs/agent-onboarding.md).

## Send the first message

If you haven’t chosen a mode for the channel, Claude Code and Codex start
new conversations using the Agent Client Protocol (ACP).

Open the Discord channel you selected. Mention the **provider bot** and ask a
short question with a distinctive answer, for example: “What is 17 + 25?”
Look for **42 from that bot in that conversation, after your question**.
A typing indicator, setup notice, or earlier reply is not an answer.

If nothing arrives, run `agentdesk doctor` on the execution computer (use the
executable path from your install) and follow
[If the first answer does not arrive](docs/native-installation.md#if-the-first-answer-does-not-arrive).
Don’t send the question again while the first request is still in progress.

## Further reading

- [First-time setup and recovery](docs/onboarding.md): readiness, saved drafts,
  and how setup distinguishes a new answer from an old one.
- [Native installation](docs/native-installation.md): release checksums, the
  manual start path, and optional macOS Dawn jobs.
- [Configuration and portable setup](docs/source-of-truth.md),
  [example configuration](agentdesk.example.yaml),
  [runtime setting precedence](docs/adr-settings-precedence.md#keys-resolved-through-settingsresolve),
  [reload and restart rules](docs/config-reload-classes.md), and
  [environment variables](docs/generated/env-reference.md).
- [CLI reference](docs/generated/cli-reference.md) and
  [API route inventory](docs/generated/route-inventory.md). Keep the dashboard
  on loopback unless you have followed the
  [authenticated remote access guide](docs/operations/remote-dashboard-auth.md).
- [Features and limitations](FEATURES.md),
  [session recovery and permissions](docs/agent-maintenance/session-hosts.md),
  and [node roles and runner setup](docs/operations/node-terminology.md).
- [Architecture and project structure](ARCHITECTURE.md) and
  [background workers](docs/generated/worker-inventory.md).

## Acknowledgments

AgentDesk incorporates and builds upon code from the following projects:

- **[cokacdir](https://github.com/kstost/cokacdir)** (MIT License) — A Rust-based Telegram relay for Claude Code sessions. AgentDesk was originally forked from cokacdir's Telegram relay foundation, then extended with Discord support, session management, tmux lifecycle, and turn bridge functionality.

## License

AgentDesk is licensed under the [MIT License](LICENSE).

You are free to use, modify, and distribute this software, including for commercial purposes. Under the MIT License, redistributions must retain the applicable copyright and permission notices. See [NOTICE](NOTICE) for upstream and other third-party attributions.

See [LICENSE](LICENSE) and [NOTICE](NOTICE) for full details.

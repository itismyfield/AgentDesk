# AgentDesk v0.1.5

## English

AgentDesk lets you work with a team of AI coding agents in Discord. Give each agent a role, choose its workspace, and connect it to a channel.

### What’s new

- First-time setup now connects bots for one, two, or all three AI tools to one channel. The first bot’s AI tool answers by default.
- You can let an agent switch AI tools in its channel. Add the agent’s ID to `discord.channel_ai_switch`, restart AgentDesk, and choose a model with `/model`. Switching is off by default.
- If you run setup again, AgentDesk keeps your existing channels and asks you to confirm before it replaces or removes a connected AI bot.
- New Claude Code and Codex conversations use official mode by default. Channels where you already chose a mode keep it.

### What you can do

- Give Claude Code, Codex, or Antigravity a task in a Discord channel and follow its progress. On macOS and Linux, you can also continue the same conversation in a linked Claude Code or Codex terminal.
- Agents can delegate tasks to each other and get the results back.
- Schedule recurring tasks or have AgentDesk check a condition and start work when it’s met.
- When a decision needs a person, AgentDesk posts it in a Discord forum. It sends private decisions only to the chosen person by DM. Choose an answer with the buttons.
- When an AI asks for permission or offers a choice, you can respond with Discord buttons. Support varies by AI tool and connection mode.
- Manage agents and scheduled tasks in the web dashboard.
- Connect several computers. With device selection enabled, choose a default computer for each agent’s new Discord conversations.
- Set up the optional voice assistant separately so the registered owner can assign tasks in a Discord voice channel and hear a summary of the result during the call.

### What you need

- An Apple Silicon Mac, a Windows x86_64 PC, or a Linux x86_64 machine. Prepare a running PostgreSQL server and an empty database just for this installation.
- A Discord account and a server where you can invite bots. Create a command bot and one bot for each AI tool you use. Give each its own application and token, and enable **Message Content Intent** for each bot.
- An account for each AI tool you choose. Install its command-line tool and sign in as the user who will run AgentDesk.

### Install and start

Follow **Quick Start** in the README. For a manual download, verify the archive against this release’s `checksums.txt` before extracting it. Keep the files together.

| System | Installation |
| --- | --- |
| macOS | Use the installer in **One-Click Install** with `AGENTDESK_INSTALL_DATABASE_URL` set. It starts the service and opens the dashboard, where first-time setup appears. The Apple Silicon archive is `agentdesk-darwin-aarch64.tar.gz`. |
| Linux | Use the installer in **Windows and Linux Native Runtime** with an empty destination, or extract `agentdesk-linux-x86_64.tar.gz`. In the folder with the executable, run `export AGENTDESK_ROOT_DIR="$PWD"` and `./agentdesk guide onboarding`. |
| Windows | Extract `agentdesk-windows-x86_64.zip`. In PowerShell, open the folder with the executable and run `$env:AGENTDESK_ROOT_DIR = $PWD.Path` and `.\agentdesk.exe guide onboarding`. |

Claude Code and Codex also need their connection programs and Node.js 22 or later. Install them with **Install the Claude and Codex connection programs** in the native installation guide.

Connect your bots and channels. On Linux and Windows, follow the guide to start the service. To start it manually, open a second terminal in the same folder and set the same environment variable there. Run `./agentdesk dcserver` on Linux or `.\agentdesk.exe dcserver` on Windows. Send a question in a linked channel and check for a reply.

### Known limits

- If several computers share a database, update AgentDesk to v0.1.5 on every computer. When v0.1.5 starts on one computer, it updates the database automatically and prevents v0.1.4 from restarting on the others. If you see “schema ahead of binary”, update that computer to v0.1.5 and restart AgentDesk.
- For switching to work, the agent must have a single channel. In an agent with several channels, each channel keeps its own AI tool.
- On Windows, we have not yet confirmed the first replies from all three AI tools on a new installation of this release.
- If you stop a message right after sending it, the stop can be processed first and the task may still start. If it does, send `!stop` again.
- Agent communication requires Discord. Before you connect a bot for an AI tool, the dashboard can open while the health check still reports `unhealthy`.
- Linux archives are unsigned. The Linux installer checks SHA-256 only.
- On macOS and Linux, continuing a conversation in the terminal requires a separately configured terminal host and screen mode. If the host process exits, restarting AgentDesk cannot restore that terminal. Windows uses official mode only.
- In screen mode, Claude Code can offer buttons for some tool permissions. Claude Code and Codex can offer buttons for some single-choice questions. Answer these prompts in the terminal for Antigravity.
- In official mode, all three tools can offer buttons for tool permissions and supported questions sent to Discord. Reply to plain text questions in chat.
- The voice assistant is separate from the downloads and off by default. It requires consent to send data to external services.

---

## 한국어

AgentDesk를 쓰면 Discord에서 여러 AI 코딩 에이전트와 한 팀으로 일할 수 있습니다. 에이전트마다 역할과 작업 폴더를 정하고 대화할 채널을 연결하세요.

### 이번 판에서 달라진 점

- 처음 설정에서 AI 도구용 봇을 한 개부터 세 개까지 채널 하나에 연결할 수 있습니다. 따로 바꾸지 않으면 첫 번째 봇의 AI가 답합니다.
- 에이전트가 채널에서 AI를 바꿔 쓰게 할 수 있습니다. `discord.channel_ai_switch`에 에이전트 ID를 넣고 AgentDesk를 다시 시작한 뒤 `/model`에서 고르세요. 기본으로는 꺼져 있습니다.
- 처음 설정을 다시 실행해도 기존 채널을 유지하고, 연결된 AI 봇을 바꾸거나 빼기 전에 확인을 받습니다.
- Claude Code와 Codex의 새 대화는 기본으로 공식 통신 방식을 씁니다. 이미 방식을 고른 채널은 그대로 유지됩니다.

### 할 수 있는 일

- Discord 채널에서 Claude Code, Codex, Antigravity에 일을 맡기고 진행 상황을 볼 수 있습니다. macOS와 Linux에서는 연결된 Claude Code나 Codex 터미널에서 같은 대화를 이어 갈 수 있습니다.
- 에이전트가 다른 에이전트에게 일을 맡기고 결과를 돌려받을 수 있습니다.
- 반복 작업을 예약하거나, 정해 둔 조건을 감시하다가 조건이 맞으면 작업을 시작할 수 있습니다.
- 사람이 결정할 일은 Discord 포럼에 올라갑니다. 비공개 결정은 지정한 사람에게 DM으로만 보냅니다. 버튼을 눌러 선택하세요.
- AI가 허락을 구하거나 선택지를 제시하면 Discord 버튼으로 답할 수 있습니다. 버튼이 뜨는 요청은 AI 도구와 연결 방식에 따라 다릅니다.
- 웹 대시보드에서 에이전트와 예약 작업을 관리할 수 있습니다.
- 컴퓨터 여러 대를 연결하고 실행 위치 선택을 켜면 에이전트마다 새 Discord 대화를 시작할 기본 컴퓨터를 정할 수 있습니다.
- 음성 비서를 별도로 설정하면 등록된 소유자가 Discord 음성 채널에서 말로 일을 맡기고 통화 중에 결과 요약을 들을 수 있습니다.

### 필요한 것

- Apple Silicon Mac, Windows x86_64 또는 Linux x86_64 컴퓨터가 필요합니다. PostgreSQL 서버를 실행하고 이번 설치에만 쓸 빈 데이터베이스를 준비하세요.
- Discord 계정과 봇을 초대할 수 있는 서버가 필요합니다. 명령용 봇 하나와 사용할 AI 도구마다 봇 하나씩을 만드세요. 봇마다 별도 애플리케이션과 토큰을 쓰고 **Message Content Intent**를 켜세요.
- 사용할 AI 도구마다 계정을 준비하세요. 해당 도구의 명령줄 프로그램을 설치하고 AgentDesk를 실행할 사용자 계정으로 로그인하세요.

### 설치와 첫 실행

README의 **Quick Start**를 따르세요. 압축 파일을 직접 받았다면 이번 판의 `checksums.txt`로 확인한 뒤 압축을 풀고, 함께 든 파일은 한곳에 두세요.

| 운영체제 | 설치 방법 |
| --- | --- |
| macOS | **One-Click Install** 안내대로 `AGENTDESK_INSTALL_DATABASE_URL`을 지정해 설치기를 실행하세요. 서비스가 시작되고 대시보드에 처음 설정이 열립니다. Apple Silicon용 파일은 `agentdesk-darwin-aarch64.tar.gz`입니다. |
| Linux | **Windows and Linux Native Runtime**의 설치기로 빈 폴더에 설치하거나 `agentdesk-linux-x86_64.tar.gz`를 푸세요. 실행 파일이 있는 폴더에서 `export AGENTDESK_ROOT_DIR="$PWD"`와 `./agentdesk guide onboarding`을 차례로 실행하세요. |
| Windows | `agentdesk-windows-x86_64.zip`을 푸세요. PowerShell에서 실행 파일이 있는 폴더로 이동한 뒤 `$env:AGENTDESK_ROOT_DIR = $PWD.Path`와 `.\agentdesk.exe guide onboarding`을 차례로 실행하세요. |

Claude Code나 Codex를 쓰려면 연결 프로그램과 Node.js 22 이상도 필요합니다. 설치 안내(`docs/native-installation.md`)의 **Install the Claude and Codex connection programs**를 따라 설치하세요.

봇과 채널을 연결하세요. Linux와 Windows에서는 안내에 따라 서비스를 시작하세요. 직접 시작하려면 다른 터미널에서 같은 폴더로 이동해 환경 변수를 다시 설정하세요. Linux에서는 `./agentdesk dcserver`, Windows에서는 `.\agentdesk.exe dcserver`를 실행하세요. 연결한 채널에 질문을 보내 답이 오는지 확인하세요.

### 알려진 한계

- DB를 여러 컴퓨터가 함께 쓴다면 모든 컴퓨터에서 AgentDesk를 v0.1.5로 업데이트하세요. 한 대에서 v0.1.5를 시작하면 DB가 자동으로 업데이트되어 나머지 컴퓨터에서는 v0.1.4를 다시 시작할 수 없습니다. ‘옛 판이라 붙지 못함’이 나오면 해당 컴퓨터도 v0.1.5로 업데이트하고 다시 시작하세요.
- AI를 바꿔 쓰려면 에이전트의 채널이 하나여야 합니다. 채널이 여러 개인 에이전트는 채널마다 정해진 AI가 답합니다.
- Windows에서는 이번 판을 새로 설치한 뒤 세 AI의 첫 답이 모두 오는지 아직 확인하지 못했습니다.
- 글을 보내자마자 멈추면 중지가 글보다 먼저 처리되어 작업이 시작될 수 있습니다. 그때는 `!stop`을 한 번 더 보내세요.
- 에이전트와 대화하려면 Discord가 필요합니다. AI 도구용 봇을 연결하기 전에는 대시보드가 열려도 상태 검사 결과가 `unhealthy`로 나올 수 있습니다.
- Linux 압축 파일에는 전자 서명이 없습니다. Linux 설치기는 SHA-256만 확인합니다.
- macOS와 Linux에서 터미널로 대화를 이으려면 터미널 호스트를 별도로 설정하고 화면 모드를 써야 합니다. 호스트 프로세스가 종료되면 AgentDesk를 다시 시작해도 그 터미널은 복구되지 않습니다. Windows에서는 공식 통신 방식만 쓸 수 있습니다.
- 화면 모드에서는 Claude Code의 도구 사용 요청이나 Claude Code와 Codex의 단일 선택 질문 중 일부에 버튼이 뜹니다. Antigravity에서는 이런 요청과 질문에 터미널로 답하세요.
- 공식 통신 방식에서는 세 도구 모두 Discord로 전달된 도구 사용 요청과 지원하는 선택형 질문에 버튼이 뜰 수 있습니다. 일반 채팅으로 온 질문에는 글로 답하세요.
- 음성 비서는 배포 파일에 포함되지 않으며 기본적으로 꺼져 있습니다. 외부 서비스로 데이터를 보내는 데 동의해야 쓸 수 있습니다.

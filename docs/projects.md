# Projects

A project is a list of tasks that AgentDesk works through on its own. Each task
moves through the same stages, such as build, review, and merge. You choose the
stages, who does each one, and where a person has to approve.

## What you can do

- Add tasks, and say which ones must finish before others start.
- Give building and reviewing to different agents.
- Send failed work back to an earlier stage.
- Ask for your approval at a stage, or leave that stage out.
- Watch every task on a board, and stop or resume the project at any time.

AgentDesk does not break a goal into tasks for you. Add the tasks yourself or
ask an agent to add them.

## Before you start

Register a workspace in `agentdesk.yaml`. `decision_agent` is the agent whose
Discord channel receives approval requests. `tools` lists the programs
AgentDesk may run for a stage; each one must be an executable in `tools_dir`.

```yaml
workspaces:
  home:
    name: Home
    decision_agent: my-agent
    tools_dir: ~/agentdesk-tools
    tools:
      merge_pr: {argv: [merge_pr.sh]}
```

Opening a pull request, reading its checks, and merging it are tools you supply.
Without a merge tool, a project cannot merge.

## Start a project

1. Open **Projects** in the dashboard and create a project.
2. Pick a pipeline: a copy of another project's, the PABCD example, or a blank
   draft. Choose an agent for each role, then save. Nothing runs yet.
3. Choose **New item** to add a task. Set its priority and say what counts as
   done. Without both, it stays a draft and does not run.
4. Choose **Start project**.

## Turn approval on or off

An approval is a stage that asks a question. Add one to be asked, or leave it out
to let tasks continue without you. This one checks the result of a stage named `make`:

```json
{"id": "approve", "name": "Approve", "judges": "make", "run": {"decision": {
  "ask": "Ship this result?",
  "options": [{"key": "yes", "label": "Ship it", "result": "pass"},
              {"key": "no", "label": "Send it back", "result": "fail"}]}}}
```

To see where each task is, run `agentdesk project status <project-id>`.

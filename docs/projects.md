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

AgentDesk can split one large task into smaller ones when its design stage
returns a list. See [Split a large task](#split-a-large-task). For anything else,
add the tasks yourself or ask an agent to add them.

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

## Optional cloud implementation stages

Leave `workspaces.<workspace>.clouds` empty to run everything on your computers.
To opt in, register a dedicated adapter under `tools` and configure a cloud name
with a provider, its tool, a seat limit, exact `owner/repo` names and stage IDs.
Adapters are not regular pipeline tools. Update all participating computers
before adding this setting. Check that pushes to temporary branches cannot
access production secrets or trigger deployment. No service adapter is bundled.

Only an issue-backed, non-private implementation stage with a deadline and one
commit output is eligible. If its input includes a person’s decision, an
unrecognized field, a detected secret or an internal address, it stays local.
The adapter receives a run ID, an approved task, and a branch at a verified
remote commit. It does not receive the submission token or the server environment.

The item’s run record shows the cloud and its HTTPS session link, if supplied.
After a restart, AgentDesk looks up the same run instead of starting it again.
If the adapter cannot confirm a stop, the run says the session may still be
active. Check it before retrying paid work.

## Start a project

1. Open **Projects** in the dashboard and create a project.
2. Pick a pipeline: a copy of another project's, the PABCD example, or a blank
   draft. Choose an agent for each role, then save. Nothing runs yet.
3. Choose **New item** to add a task. Set its priority and say what counts as
   done. Without both, it stays a draft and does not run.
4. Choose **Start project**.

## Share stages between projects

Open the **Pipeline** tab and choose **Import stage bundle**. Pick a visible
source project, one of its saved revisions, and the stages to use. Name the
bundle, choose the local stages for its external references, and rename any
clashing stage IDs. Preview the server-expanded definition before saving.
The source project and existing task revisions do not change.

Bundles display together only when the steps can be folded without hiding an
intervening step or creating a circular graph. Open a bundle to read its stages;
to change incoming links, use **Change bound stages**. An expanded stage can
link out to an ordinary stage. When a selected source stage changes, choose
**Upgrade to revision** and review the full differences before saving.
An unavailable private source can only be detached. **Detach** keeps the steps
but frees them for independent editing. If a save is refused, the draft stays
open. The board can fold adjacent bundle columns, adds their counts, and labels
cards by their original stage. Revision history shows bundle upgrades.

## Turn approval on or off

An approval is a stage that asks a question. Add one to be asked, or leave it out
to let tasks continue without you. This one checks the result of a stage named `make`:

```json
{"id": "approve", "name": "Approve", "judges": "make", "run": {"decision": {
  "ask": "Ship this result?",
  "options": [{"key": "yes", "label": "Ship it", "result": "pass"},
              {"key": "no", "label": "Send it back", "result": "fail"}]}}}
```

## Split a large task

Give the design stage an `items` output and turn on `optional` for that stage and
for every building stage that another stage follows:

```yaml
stages:
  - id: design
    name: Design
    optional: true
    run: {agent: designer, brief: "Write the design. Split a large task into items."}
    outputs: {doc: file, items: data}
  - id: design_review
    name: Design review
    judges: design
    run: {agent: reviewer, brief: "Check the design and the list."}
    criteria: [{id: scope, text: "The list covers the whole task"}]
  - id: implement
    name: Build
    optional: true
    needs: [design]
    run: {agent: implementer, brief: "Build it."}
    outputs: {commit: commit}
  - id: merge
    name: Merge
    optional: true
    needs: [implement]
    run: {tool: merge_pr}
    outputs: {main_commit: commit}
  - id: close
    name: Close the issue
    needs: [merge]
    run: {tool: close_issue}
    outputs: {issue: data}
```

The design returns 2 to 10 items, or `[]` to build the task as it is. Each item
names the files it changes and the items it waits for. Every completion criterion
of the large task goes to exactly one item, with the same ID and text. AgentDesk
refuses a list that breaks a rule and tells the designer why.

The items appear once every check on the design has passed. To approve a split
yourself, add an approval that judges `design`. The large task then waits for all
of its items to finish and runs only the stages that are left, such as closing
the issue. The items stay in AgentDesk; no GitHub sub-issues are made.

If you reopen the issue, the design runs again for the criteria that are left. An
item that repeats a criterion already deployed also needs `repeat_reason` in its
`input`, saying why the earlier fix was not enough.

Without an `items` output, nothing about your stages changes.

## Check progress

To see where each task is, run `agentdesk project status <project-id>`.

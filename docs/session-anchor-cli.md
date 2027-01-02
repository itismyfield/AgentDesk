# CLI session anchors

`scripts/session-anchor.py` is the common CLI helper. Install it as a regular
file where Python 3.11 or later is available, or use the optional
`scripts/session-anchor.zsh` function with `ADK_SESSION_ANCHOR_HELPER` set to
its installed path. Without that setting the function finds
`session-anchor.py` on `PATH`. `ADK_SESSION_ANCHOR_PYTHON` can select an
interpreter. Existing shell aliases, permission flags, and per-host compact
windows belong to the operator's shell profile; AgentDesk does not install or
rewrite them.

On a new CLI process the helper reads the configured Memento MCP endpoint and
credential environment variable, initializes MCP, and reads `context`. It builds
the `[ANCHOR MEMORY]` section from `anchors.permanent[]` verbatim and appends
only that section. Claude uses `--append-system-prompt`; Codex uses
`developer_instructions`. Existing custom
system prompts, appended instructions, model/permission options, and user prompts
are preserved. Codex user/profile/trusted-project developer instructions are
merged before the anchor addition. Built-in system instructions are not replaced.

Scope resolution is `MEMENTO_WORKSPACE`, then the canonical Git repository name
using `--git-common-dir` (including worktrees), normalized to lowercase ASCII
letters/digits and hyphen separators (`AgentDesk` becomes `agentdesk`). Explicit
`MEMENTO_WORKSPACE` values are preserved verbatim. Codex `-C`/`--cd` is respected.
Outside a repository, context's key-default workspace is **not** assumed global:
an additional `recall(isAnchor=true, excludeSeen=false)` requests explicit workspace
metadata, verifies its count against context, and retains only `workspace:null`
fragments. Missing metadata/count mismatches fail open without injecting a partial
or mixed scope. `MEMENTO_MCP_URL` can explicitly override the configured endpoint.

The helper only reads anchors. For global writes, pass `workspace=""` (an empty string) and `agentId=default` to `remember`. See [memory scopes](memory-scope.md).

An existing tmux session is only attached. Resume/continue/fork use saved provider
instructions without fetching or retrofitting anchors, with a short notice.
Therefore old sessions created before this change do not gain anchors; start a
new process for that. `/clear` and compaction within a newly launched process use
the process's persistent instruction setting. They do not trigger a fresh MCP
read. This design establishes the persistent CLI instruction input; live model
behavior across compaction has not been tested with a paid model request.

Help, version, and management commands do not fetch anchors. MCP/config errors,
timeouts, empty results, and malformed/oversize anchor sections leave the original
invocation intact. Diagnostics contain neither credentials nor response content.

Run offline regression checks with:

```sh
python3 -m unittest discover -s scripts/__tests__ -p test_session_anchor.py -v
zsh -n scripts/session-anchor.zsh
```

Tests use fake Claude/Codex/tmux executables and a local fake MCP server. They cover
explicit launcher arguments, command escaping, configuration preservation, worktree
and global isolation, resume/attach, failures, and fixture compact-window settings.
No LLM request is made.

Codex configuration source: [official sample configuration](https://learn.chatgpt.com/docs/config-file/config-sample)
and [configuration precedence](https://learn.chatgpt.com/docs/config-file/config-basic).
The installed Codex `--help` and Claude `--help` confirm the supported CLI flags.

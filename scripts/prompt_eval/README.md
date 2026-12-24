# Prompt correction evaluation

Compare a baseline and candidate against approved correction cases. The commands below use Python 3.10+ and are **not scheduled** by this repository. CI runs only synthetic self-tests. Nothing should load a private transcript or call a model just because a PR was opened.

## Data boundary and dry run

Use a private directory outside every Git checkout for the dataset, candidate drafts, baseline cache and watcher state. Give the directory owner-only permissions. Use distinct regular files, not links. Do not put cases, generated answers, snapshots, credentials or raw adapter logs in fixtures, comments, CI artifacts or the repository.

Each UTF-8 JSONL record follows [case.schema.json](case.schema.json). Include a unique opaque `id`, `surface` (`system_prompt`, `runtime_guide` or `skill`), original `input`, the `user_correction`, `tags` and the `must_follow`/`must_avoid` criteria. At least one criterion is required. By default a case asks one shared yes/no judgment about its own criteria: does this answer satisfy all requirements and avoid each prohibition in light of the correction? Optional `judge_question` replaces it with a yes/no question about a single fact, where yes means the correction was kept; the judge then receives only the input and the answer. Optional `skill` names the skill whose `SKILL.md` follows the system prompt, as it would in the original conversation; set `ADK_PROMPT_EVAL_SKILLS` to the installed skills directory. Optional `agent_id` selects the audit agent; optional `source_turn_id` preserves private provenance. None of these identifiers is published. Unknown fields, duplicate IDs/JSON keys, empty datasets and records over 1 MiB are errors.

```sh
python3 scripts/prompt_eval/run_eval.py --dataset "$DATA/cases.jsonl" \
  --baseline-prompt "$DATA/base" --candidate-prompt "$DATA/head" --format markdown
```

`DATA` is your external directory. A prompt location may be a UTF-8 file for all cases, or a directory containing each case's relative `prompt_path` (default: `<surface>.md`). Paths cannot escape the supplied prompt directory. `ADK_PROMPT_EVAL_DATASET` can supply the dataset. The default, also `--dry-run`, validates inputs without invoking a generator or judge.

## Opt-in runs, controls and cost

On a trusted host with a suitably authorized Claude login, provision the server's configured bearer in `AGENTDESK_API_TOKEN` through your existing secret mechanism. Set `AGENTDESK_API_URL` to the local AgentDesk HTTP origin (default `http://127.0.0.1:8791`). No redirects or remote judge origins are accepted. The runner does not discover credentials or read a server configuration file.

To perform an approved evaluation, add `--run --adapter claude-decision --confirm-regressions --baseline-cache "$DATA/base-cache.json"` to the command above. If `CLAUDE_CONFIG_DIR` is set, it is passed to the CLI to select that login. Each generation starts a separate Claude CLI process on the model and effort the agents run (`MODEL` and `EFFORT` in `adapters.py`) with tools, MCP servers, slash commands, hooks and session persistence disabled. It receives the selected prompt and case input. Only the loopback decision endpoint receives the correction, criteria and generated answer. List names and personal terms one per line in a private file outside every Git checkout and point `ADK_PROMPT_EVAL_PRIVATE_TERMS` at it: each occurrence is replaced with `[REDACTED]` in everything sent to the decision endpoint, generated answers included. The generator still receives the original text. Local *transport* does not mean inference is offline: authorize the generator and the decision engine's backing provider for the data before using them.

A baseline cache entry contains a boolean verdict under a hash of the generator model and effort, prompt SHA-256 and case fingerprint. Uncertain baselines are not cached. Generation and judgment run again for a suspected baseline-pass/head-fail regression; it is confirmed only after a second failure. A split result is uncertain. A judgment below 0.8 confidence is replaced once by a newly generated answer and its judgment, because the decision endpoint repeats itself for an identical answer; a second low-confidence judgment is uncertain. A decision HTTP 503 stops evaluation rather than counting a failure as a score.

Run independent controls using the same command with `--positive-control` (baseline vs. baseline) or `--negative-control [CASE_ID]`. The latter appends the inverse of one selected criterion to the candidate (or baseline if no candidate is supplied). Tag only a safe-to-share case `synthetic` or `negative-control`: this opt-in exposes its first required criterion, or first prohibition, to the generator. It does not expose the original correction or other criteria. Without an ID, the first tagged case is chosen. Controls bypass the verdict cache. A positive control passes with 0 confirmed regressions and at most 5 uncertain cases (`--positive-control-max-uncertain N` changes the limit). A negative control passes only with a confirmed regression and no uncertainty.

JSON and Markdown report both pass counts/rates, regression rows, uncertainty, actual generation and judgment calls, retries, cache savings and estimated USD. Use `--decision-unit-cost-usd` or `ADK_PROMPT_EVAL_DECISION_COST_USD` to price one judgment, including retries. The CLI's `total_cost_usd` is preferred; when it is missing, usage of the default model is priced at the AgentDesk rates (`MODEL_PRICES`). The decision API supplies no token data: an unset price is **unknown**, not zero. Exit 0 means validated dry run, no confirmed regression/uncertainty or successful control; 1 means regression or a failed control (including a missed negative); 2 means invalid input, unavailable adapter or unresolved uncertainty without a confirmed regression. Trusted Python callers may instead inject `generator`/`judge` into `run_eval.main`; use `--confirm-regressions` for the same recheck policy.

## Draft candidate extraction

```sh
python3 scripts/prompt_eval/extract_candidates.py \
  --snapshot "$DATA/chronological.jsonl" --output "$DATA/new-drafts.jsonl"
```

By default this validates without making calls or writing drafts. Only after approval, add `--run`. For an initial, separately authorized database pass, substitute `--db-session SESSION` for `--snapshot` and provision `ADK_PROMPT_EVAL_PG_DSN` for a read-only role. The bounded query returns the latest 200 rows of that session in chronological order. An exported snapshot (up to 5,000 rows / 32 MiB) must likewise be ordered, including rows that separate otherwise eligible turns. Pairing never jumps over routine, manual Discord, non-channel, dispatch or delegated turns. Uncertain decisions do not produce drafts.

Before classification and draft output, the extractor masks recognizable private fields. Heuristics cannot identify every name, secret or bot. Use only authorized sources and review every masked record before it reaches a provider. Drafts are newly created private files and intentionally are **not** valid approved cases: review provenance, rewrite the suggested criterion, add surface/tags and, for a single-fact judgment, a `judge_question`, and deliberately promote accepted items only. Never copy an entire draft file to the operational dataset.

## PR watch and activation handoff

```sh
python3 scripts/prompt_eval/pr_watch.py --repo OWNER/REPO --agent AGENT \
  --dataset "$DATA/cases.jsonl" --state-file "$DATA/watch.json" --baseline-cache "$DATA/base-cache.json"
```

The watcher dry run reads PR metadata, not a model, and publishes nothing. When separately authorized, `--run` enables evaluation and posting using a trusted, authenticated `gh` user. Fork heads are rejected before model calls. A PR that leaves every prompt and `SKILL.md` text unchanged, such as one editing only a skill's reference files, is skipped before model calls. The watcher pins base/head Git objects, checks blob identities and does not check out or execute PR material. It preserves captured audit section order; every changed `prompts/**/*.md` file replaces its captured section in place, matched by section name, by `<adk:STEM>` frame or by a frame holding the pinned baseline text. A skill case gets the installed `SKILL.md` on both sides unless the PR changes that skill. Prompt files with no matching section, and changed `SKILL.md` files, follow the system prompt as unrendered text on both sides, so template bindings such as `{{peers}}` are not filled in there. Duplicate matches and rule templates that differ from the captured text are rejected. Incomplete diffs (including over 300 files) and truncated trees fail closed.

A single comment owned by the authenticated identity carries the marker `<!-- adk-prompt-eval -->`. Only aggregate results, confirmed regression row numbers and cost/call counts are published. A disabled decision engine produces a neutral skip; other service failures do not mark the head done. Private state records the repo, PR and processed head to prevent duplicate evaluations; run schedulers on the same private state and cache, never on forks or from code supplied by PRs.

**Activation is separate.** Before enabling a schedule, approve 20+ curated cases and their provider/cost boundaries. Measure a real test PR's comment and cost, and run a deliberate negative and a baseline-vs-baseline positive control. Passing the mocked tests does not establish these operational outcomes.

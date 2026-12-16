# Prompt correction evaluation

Keep correction records in an approved **external** dataset, never in a checkout,
fixture, PR, or CI artifact. The CI self-test uses only synthetic fixtures. The
runner never discovers a dataset or uses credentials by default.

## Dataset and prompt selection

Each UTF-8 JSONL line is one [record](case.schema.json). Use a unique opaque
`id`, a `surface` (`system_prompt`, `runtime_guide`, or `skill`), the
original `input`, `user_correction` for the judge, and explicit
`must_follow` and `must_avoid` rule arrays. At least one rule is required.
`tags` is a string array and can be empty. Unknown fields, duplicate IDs
or JSON keys, empty files, blank/invalid records, and rows over 1 MiB are
errors. The dataset must be a regular file outside this repository even
after resolving symbolic links.

A prompt argument can be a UTF-8 text file (used for all cases) or a directory.
For directories, each case uses `<surface>.md` by default, or the optional
portable relative `prompt_path` identifying the corresponding file in both
versions. The resolved prompt must stay inside its selected directory.

```sh
python3 scripts/prompt_eval/run_eval.py \
  --dataset ../prompt-eval-data/cases.jsonl \
  --baseline-prompt prompts-before --candidate-prompt prompts-after --format markdown
```

Set `ADK_PROMPT_EVAL_DATASET` instead of `--dataset` if preferred. With
neither, the command exits with an instruction. The default (also
`--dry-run`) only validates the dataset and prompts; it makes no model or
judge calls and reports no scores.

## Attaching a generator and judge

A trusted Python entry point can call `scripts.prompt_eval.run_eval.main`
with keyword arguments `generator` and `judge` implementing the
`Generator` and `Judge` protocols. Pass the same CLI flags and explicitly
add `--run` to evaluate. The built-in CLI doesn't import adapter code from
arguments, environment, or the dataset, and no real API adapter is enabled
or included. An operator may attach a local fake or a separately authorized
provider adapter here; inspect its outputs and retention before allowing it
to receive any real evaluations.

Generation receives only the prompt and the input, not the correction or
expected behavior. The judge receives the same policy criteria for both
answers and returns a boolean. Adapters must not log prompts, text, or
answers. Runner reports include aggregate counts, pass rates, adapter
invocation counts, and source row numbers for baseline-PASS/candidate-FAIL
cases. They exclude dataset IDs, paths, tags, conversations, answers, and
raw adapter errors. Invocation counts are not provider billing or retry counts.

Exit codes: `0` for a valid dry run or no regressions, `1` for one or more
regressions, and `2` for input, configuration, or adapter errors. A zero
regression count does not imply both prompts passed every case.

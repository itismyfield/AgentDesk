#!/usr/bin/env bash
set -euo pipefail

if [[ "${TRACE-}" == "1" ]]; then
  set -x
fi

SELF_NAME="$(basename "$0")"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REAL_FAILURE_PREDICATE="$SCRIPT_DIR/ci/real-failure-predicate.sh"
# shellcheck source=/dev/null
source "$REAL_FAILURE_PREDICATE"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

CURRENT_IDS_FILE="$TMP_DIR/current-ids.txt"
PREVIOUS_IDS_FILE="$TMP_DIR/previous-ids.txt"
CURRENT_PASSED_IDS_FILE="$TMP_DIR/current-passed-ids.txt"
PREVIOUS_PASSED_IDS_FILE="$TMP_DIR/previous-passed-ids.txt"
CURRENT_META_FILE="$TMP_DIR/current-meta.tsv"
OPEN_ISSUES_FILE="$TMP_DIR/open-issues.tsv"

: >"$CURRENT_IDS_FILE"
: >"$PREVIOUS_IDS_FILE"
: >"$CURRENT_PASSED_IDS_FILE"
: >"$PREVIOUS_PASSED_IDS_FILE"
: >"$CURRENT_META_FILE"
: >"$OPEN_ISSUES_FILE"

# #4245: A one-off infrastructure-level termination (SIGTERM / signal 15 / exit
# 143 / runner shutdown) is flaky runner pressure and is skipped (#3991). But the
# SAME job terminating this way across N *consecutive* main runs is no longer
# flake — it is a deterministic infra regression (typically OOM) that today stays
# permanently silent because the 2-consecutive real-failure promotion condition
# is never met (infra terminations record no identifier). This is the consecutive
# streak threshold at which a persistent infra termination is escalated to a
# ci-red issue. 1–2 occurrences remain skipped (anti-flake intent preserved).
SIGTERM_ESCALATION_STREAK="${SIGTERM_ESCALATION_STREAK:-3}"

usage() {
  cat <<EOF
Usage: $SELF_NAME [--self-test]
EOF
}

api_base_url() {
  local raw="${AGENTDESK_API_URL-}"
  raw="${raw%"${raw##*[![:space:]]}"}"
  raw="${raw#"${raw%%[![:space:]]*}"}"
  printf '%s' "${raw%/}"
}

require_cmd() {
  local name="$1"
  if ! command -v "$name" >/dev/null 2>&1; then
    echo "missing required command: $name" >&2
    exit 1
  fi
}

sanitize_filename() {
  local raw="$1"
  raw="${raw//[^A-Za-z0-9_.-]/_}"
  printf '%s' "$raw"
}

# Main-only jobs carry a " (main)" suffix to stay distinct from PR required
# contexts; strip it so triage identity survives the rename across runs.
triage_job_identity() {
  local job_name="$1"
  printf '%s' "${job_name% (main)}"
}

MAIN_TITLE='기본 브랜치에서 반복해서 실패한 검사를 복구한다'
NIGHTLY_TITLE='야간 검사에서 발견한 실패를 해결한다'
PLATFORM_TITLE='배포 후보의 Windows 검사 실패를 해결한다'
OLD_NIGHTLY_TITLE='[ci-red] CI Nightly 실패(main)'

extract_identifier_from_title() {
  local title="$1"
  if [[ "$title" =~ ^\[ci-red\]\ (.+)\ 실패\ \(main\)$ ]]; then
    printf '%s' "${BASH_REMATCH[1]}"
  fi
}

ensure_label() {
  local mode="$1" repo="$2" label="$3" color="$4" description="$5"
  local -a cmd=(gh label create "$label" --repo "$repo" --color "$color" --description "$description")
  if [[ "$mode" == series ]]; then
    "${cmd[@]}" --force >/dev/null
  else
    "${cmd[@]}" >/dev/null 2>&1 || true
  fi
}

file_has_exact_line() {
  local path="$1"
  local needle="$2"
  grep -F -x -q -- "$needle" "$path"
}

append_unique_line() {
  local path="$1"
  local line="$2"
  if ! file_has_exact_line "$path" "$line"; then
    printf '%s\n' "$line" >>"$path"
  fi
}

lookup_open_issue_by_identifier() {
  local identifier="$1"
  awk -F '\t' -v identifier="$identifier" '$1 == identifier { print $2; exit }' "$OPEN_ISSUES_FILE"
}

lookup_current_meta_field() {
  local identifier="$1"
  local field_index="$2"
  awk -F '\t' -v identifier="$identifier" -v field="$field_index" '
    $1 == identifier {
      print $field
      exit
    }
  ' "$CURRENT_META_FILE"
}

load_open_issues() {
  local repo="$1"
  local line number title identifier issues
  issues="$(gh issue list --repo "$repo" --label ci-red --state open --limit 200 --json number,title,body)"
  jq -e 'type=="array" and length<200 and all(.[];
      (.number|type=="number" and .>0 and .==floor) and (.title|type=="string" and length>0)
      and has("body") and (.body==null or (.body|type=="string")))' <<<"$issues" >/dev/null || return 1
  : >"$OPEN_ISSUES_FILE"
  while IFS= read -r line; do
    [[ -n "$line" ]] || continue
    number="$(jq -r '.number' <<<"$line")"
    title="$(jq -r '.title' <<<"$line")"
    [[ "$title" != "$NIGHTLY_TITLE" && "$title" != "$OLD_NIGHTLY_TITLE" && "$title" != "$PLATFORM_TITLE" ]] || continue
    if jq -e '(.body // "") | (contains("<!-- agentdesk:ci-nightly:main -->") or contains("<!-- agentdesk:ci-platform:main -->"))' <<<"$line" >/dev/null; then continue; fi
    identifier="$(jq -r '(.body // "" | split("\n") | map(rtrimstr("\r"))) as $lines |
      [$lines[] | select(startswith("CI Main ID: ")) | ltrimstr("CI Main ID: ")] |
      if length == 0 then "" elif length==1 and (.[0]|length>0) and
        (.[0] as $id | ($lines|index("CI Main ID: "+$id)) as $pos |
          ($lines|index("<details>")) != null and ($lines|index("<details>")) < $pos and ($lines|index("</details>")) > $pos) then .[0]
      else error("invalid CI Main ID") end' <<<"$line")"
    if [[ -z "$identifier" ]]; then
      [[ "$title" != "$MAIN_TITLE" ]] || return 1
      identifier="$(extract_identifier_from_title "$title")"
    fi
    if [[ -n "$identifier" ]]; then
      [[ -z "$(lookup_open_issue_by_identifier "$identifier")" ]] || return 1
      printf '%s\t%s\t%s\n' "$identifier" "$number" "$title" >>"$OPEN_ISSUES_FILE"
    fi
  done < <(jq -c '.[]' <<<"$issues")
}

fetch_job_log() {
  local repo="$1"
  local run_id="$2"
  local job_id="$3"
  local path="$4"

  if gh run view "$run_id" --repo "$repo" --job "$job_id" --log-failed >"$path" 2>"$path.stderr"; then
    return 0
  fi

  if gh run view "$run_id" --repo "$repo" --job "$job_id" --log >"$path" 2>"$path.stderr"; then
    return 0
  fi

  cat "$path.stderr" >"$path"
}

parse_failed_identifiers_from_log() {
  local log_path="$1"
  sed -nE 's/^test ([A-Za-z0-9_:]+) \.\.\. FAILED$/\1/p' "$log_path" | sort -u
}

parse_passed_identifiers_from_log() {
  local log_path="$1"
  sed -nE 's/^test ([A-Za-z0-9_:]+) \.\.\. ok$/\1/p' "$log_path" | sort -u
}

# #3991: Infrastructure-level termination is flaky runner pressure (OOM /
# SIGTERM / exit 143 / runner cancellation), not a test assertion. This is only
# consulted on the job-level fallback path — a failed job whose log has NO
# `test … FAILED` line. A real test failure produces a `test … FAILED` line and
# never reaches this check, so genuine red is never suppressed.
log_has_infra_termination() {
  local log_path="$1"
  [[ -f "$log_path" ]] || return 1
  grep -E -i -q -- \
    '(^|[[:space:](])(signal[: ]+(9|15)|(exit(ed)?( with)?|code|status)[: =]+143)([^[:alnum:]_]|$)|terminated on line [0-9]+ by signal|the operation was cancell?ed|runner has received a shutdown signal' \
    "$log_path"
}

record_failed_identifier() {
  local prefix="$1"
  local identifier="$2"
  local job_name="$3"
  local job_id="$4"
  local job_url="$5"
  local log_path="$6"

  if [[ "$prefix" == "current" ]]; then
    append_unique_line "$CURRENT_IDS_FILE" "$identifier"
    if ! awk -F '\t' -v identifier="$identifier" '$1 == identifier { found = 1 } END { exit found ? 0 : 1 }' "$CURRENT_META_FILE"; then
      printf '%s\t%s\t%s\t%s\t%s\n' "$identifier" "$job_name" "$job_id" "$job_url" "$log_path" >>"$CURRENT_META_FILE"
    fi
  else
    append_unique_line "$PREVIOUS_IDS_FILE" "$identifier"
  fi
}

record_passed_identifier() {
  local prefix="$1"
  local identifier="$2"

  if [[ "$prefix" == "current" ]]; then
    append_unique_line "$CURRENT_PASSED_IDS_FILE" "$identifier"
  else
    append_unique_line "$PREVIOUS_PASSED_IDS_FILE" "$identifier"
  fi
}

# #4245: Persistent-infra-termination track. Infra-only skips (see
# collect_failed_identifiers) are kept out of the real-failure identifier files so
# a single/double SIGTERM never trips the 2-consecutive promotion. Instead each
# infra termination is accumulated on a per-run track keyed by run id; the
# escalation loop in run_triage promotes an `infra::job::…` identifier only when
# it recurs across SIGTERM_ESCALATION_STREAK consecutive runs. `record_meta=1`
# additionally records current-run job metadata (job url / log path) so the ci-red
# issue body can be rendered, mirroring record_failed_identifier's current branch.
record_infra_identifier() {
  local run_id="$1"
  local identifier="$2"
  local job_name="$3"
  local job_id="$4"
  local job_url="$5"
  local log_path="$6"
  local record_meta="$7"
  local ids_file="$TMP_DIR/infra-ids-${run_id}.txt"

  # Pre-create the per-run track file: append_unique_line greps it first, and the
  # infra files are created lazily (unlike the eagerly `: >`-initialised id files),
  # so the very first write would otherwise emit a benign `grep: No such file`.
  [[ -f "$ids_file" ]] || : >"$ids_file"
  append_unique_line "$ids_file" "$identifier"
  if [[ "$record_meta" == "1" ]]; then
    if ! awk -F '\t' -v identifier="$identifier" '$1 == identifier { found = 1 } END { exit found ? 0 : 1 }' "$CURRENT_META_FILE"; then
      printf '%s\t%s\t%s\t%s\t%s\n' "$identifier" "$job_name" "$job_id" "$job_url" "$log_path" >>"$CURRENT_META_FILE"
    fi
  fi
}

collect_failed_identifiers() {
  local prefix="$1"
  local repo="$2"
  local run_id="$3"
  local jobs_json failed_jobs line job_id job_name job_url log_path matched identifier

  jobs_json="$(gh api "/repos/$repo/actions/runs/$run_id/jobs?per_page=100")"
  failed_jobs="$(jq '[.jobs[] | select(.conclusion == "failure")] | length' <<<"$jobs_json")"
  while IFS= read -r line; do
    [[ -n "$line" ]] || continue
    job_id="$(jq -r '.id' <<<"$line")"
    job_name="$(jq -r '.name' <<<"$line")"
    job_url="$(jq -r '.html_url // empty' <<<"$line")"
    log_path="$TMP_DIR/${prefix}-${job_id}-$(sanitize_filename "$job_name").log"
    fetch_job_log "$repo" "$run_id" "$job_id" "$log_path"

    matched=0
    while IFS= read -r identifier; do
      [[ -n "$identifier" ]] || continue
      matched=1
      record_failed_identifier "$prefix" "$identifier" "$job_name" "$job_id" "$job_url" "$log_path"
    done < <(parse_failed_identifiers_from_log "$log_path")

    if [[ "$matched" == "0" ]]; then
      # An aggregate only repeats upstream red; retain its fallback if it is the
      # sole failed job, including a skipped upstream or a broken aggregate step.
      if (( failed_jobs > 1 )) && grep -E -q \
        'aggregate-only: upstream=[A-Za-z0-9_-]+ result=(failure|cancelled|skipped)([[:space:]]|$)' "$log_path"; then
        continue
      fi
      # #3991/#3996: No `test … FAILED` assertion in a failed job's log means this
      # is a job-level fallback. Skip it as flaky ONLY when an infrastructure-level
      # termination (SIGTERM / signal 15 / exit 143 / runner cancellation) is the
      # *sole* failure signal. The shared `log_has_real_failure` predicate is the
      # source of truth for deterministic gate-failure shapes. If it matches, the
      # infra noise is incidental — promote normally so genuine red is never
      # silently dropped (false negative). Only pure infra terminations are
      # suppressed.
      if log_has_infra_termination "$log_path" && ! log_has_real_failure "$log_path"; then
        # #4245: don't drop the signal entirely — record it on the separate
        # `infra::job::…` track so a *persistent* streak (SIGTERM_ESCALATION_STREAK
        # consecutive runs) can still be escalated. A single/double occurrence
        # accumulates here but is never promoted, preserving the anti-flake intent.
        if [[ "$prefix" == "current" ]]; then
          record_infra_identifier "$run_id" "infra::job::$(triage_job_identity "$job_name")" "$job_name" "$job_id" "$job_url" "$log_path" 1
        else
          record_infra_identifier "$run_id" "infra::job::$(triage_job_identity "$job_name")" "$job_name" "$job_id" "$job_url" "$log_path" 0
        fi
        continue
      fi
      identifier="job::$(triage_job_identity "$job_name")"
      record_failed_identifier "$prefix" "$identifier" "$job_name" "$job_id" "$job_url" "$log_path"
    fi
  done < <(jq -c '.jobs[] | select(.conclusion == "failure")' <<<"$jobs_json")
}

# #4245: Lightweight infra-only pass over an older prior run (the runs before
# `previous`) used purely to measure the persistent-SIGTERM streak. It deliberately
# does NOT touch the real-failure identifier files — the 2-consecutive real-failure
# promotion still compares only current vs previous. A run only counts toward the
# streak when the job is a *pure* infra termination (no `test … FAILED` assertion
# and no real-failure signal), the identical gate the current/previous collection
# applies, so a real failure or a green run in the middle breaks the streak.
collect_infra_identifiers_only() {
  local repo="$1"
  local run_id="$2"
  local jobs_json line job_id job_name job_url log_path

  jobs_json="$(gh api "/repos/$repo/actions/runs/$run_id/jobs?per_page=100")"
  while IFS= read -r line; do
    [[ -n "$line" ]] || continue
    job_id="$(jq -r '.id' <<<"$line")"
    job_name="$(jq -r '.name' <<<"$line")"
    job_url="$(jq -r '.html_url // empty' <<<"$line")"
    log_path="$TMP_DIR/infra-${run_id}-${job_id}-$(sanitize_filename "$job_name").log"
    fetch_job_log "$repo" "$run_id" "$job_id" "$log_path"

    # A `test … FAILED` assertion means this was a real test failure, not a pure
    # infra termination — it does not extend the infra streak.
    if parse_failed_identifiers_from_log "$log_path" | grep -q .; then
      continue
    fi
    if log_has_infra_termination "$log_path" && ! log_has_real_failure "$log_path"; then
      record_infra_identifier "$run_id" "infra::job::$(triage_job_identity "$job_name")" "$job_name" "$job_id" "$job_url" "$log_path" 0
    fi
  done < <(jq -c '.jobs[] | select(.conclusion == "failure")' <<<"$jobs_json")
}

collect_passed_identifiers() {
  local prefix="$1"
  local repo="$2"
  local run_id="$3"
  local jobs_json line job_id job_name log_path matched identifier

  jobs_json="$(gh api "/repos/$repo/actions/runs/$run_id/jobs?per_page=100")"
  while IFS= read -r line; do
    [[ -n "$line" ]] || continue
    job_id="$(jq -r '.id' <<<"$line")"
    job_name="$(jq -r '.name' <<<"$line")"
    log_path="$TMP_DIR/${prefix}-pass-${job_id}-$(sanitize_filename "$job_name").log"
    fetch_job_log "$repo" "$run_id" "$job_id" "$log_path"

    matched=0
    while IFS= read -r identifier; do
      [[ -n "$identifier" ]] || continue
      matched=1
      record_passed_identifier "$prefix" "$identifier"
    done < <(parse_passed_identifiers_from_log "$log_path")

    if [[ "$matched" == "0" ]]; then
      record_passed_identifier "$prefix" "job::$(triage_job_identity "$job_name")"
    fi

    # #4245: A successful job clears any persistent infra-termination streak for
    # that job. Record the infra identifier on the passed track (unconditionally —
    # a recovered infra job may pass with per-test `... ok` lines, so `matched`
    # cannot gate this) so an escalated `infra::job::…` ci-red issue auto-closes
    # after two consecutive green runs, symmetric to the escalation.
    record_passed_identifier "$prefix" "infra::job::$(triage_job_identity "$job_name")"
  done < <(jq -c '.jobs[] | select(.conclusion == "success")' <<<"$jobs_json")
}

render_log_snippet() {
  local identifier="$1"
  local log_path="$2"

  if [[ "$identifier" == job::* || "$identifier" == infra::job::* ]]; then
    head -n 40 "$log_path"
    return 0
  fi

  if grep -F -q -- "$identifier" "$log_path"; then
    awk -v needle="$identifier" '
      index($0, needle) {
        start = NR - 3
        if (start < 1) {
          start = 1
        }
        end = NR + 6
      }
      { lines[NR] = $0 }
      END {
        if (start == 0) {
          exit 1
        }
        for (i = start; i <= end && i <= NR; i++) {
          print lines[i]
        }
      }
    ' "$log_path" | head -n 20
    return 0
  fi

  if grep -E 'FAILED|error:' "$log_path" >/dev/null 2>&1; then
    grep -E 'FAILED|error:' "$log_path" | head -n 20
  else
    head -n 20 "$log_path"
  fi
}

build_issue_body() {
  local identifier="$1" run_url="$2" head_sha="$3" job_url="$4" log_path="$5"
  local snippet repro background fence

  snippet="$(render_log_snippet "$identifier" "$log_path")"
  fence='```'
  while [[ "$snippet" == *"$fence"* ]]; do fence+='`'; done
  if [[ "$identifier" == infra::job::* ]]; then
    # #4245: persistent infra termination — not a test assertion, so there is no
    # cargo repro; point the investigation at runner resources instead.
    repro="_persistent infra-level termination (SIGTERM / signal 15 / exit 143 / OOM / runner shutdown) across ${SIGTERM_ESCALATION_STREAK} consecutive main runs; not a test assertion — investigate runner memory / timeouts_"
    background="main 의 \`CI Main\` 에서 동일 job 의 인프라 레벨 종료(SIGTERM / exit 143 / OOM / runner shutdown)가 ${SIGTERM_ESCALATION_STREAK}회 연속 관측되어 자동 생성된 ci-red 이슈입니다. 일회성 flake 가 아니라 지속성 인프라 회귀입니다."
  elif [[ "$identifier" == job::* ]]; then
    repro="_job-level failure; see failing workflow job_"
    background="main 의 \`CI Main\` 에서 동일 실패가 2회 연속 관측되어 자동 생성된 ci-red 이슈입니다."
  else
    repro="cargo nextest run --workspace --lib -E 'test(=$identifier)' --no-capture"
    background="main 의 \`CI Main\` 에서 동일 실패가 2회 연속 관측되어 자동 생성된 ci-red 이슈입니다."
  fi

  cat <<EOF
같은 검사가 여러 번 실패해 변경의 안전성을 확인할 수 없습니다.

## 왜 하나요
기본 브랜치에서 실패가 이어지면 새 변경의 영향을 구분하기 어렵습니다.

## 무엇이 달라지나요
- 실패 원인을 해결하고 검사를 다시 실행합니다.

## 완료 기준
- [ ] 해당 검사가 두 번 연속 통과합니다.

<details>
<summary>자세한 내용</summary>

CI Main ID: $identifier

$background

- 최근 red run: $run_url
- 실패 job: ${job_url:-_job url unavailable_}
- 최근 red 후보 커밋: \`$head_sha\`
- 재현 커맨드: \`$repro\`

## 실패 로그 head

${fence}text
$snippet
$fence

</details>
EOF
}

comment_for_repeat_failure() {
  local run_url="$1"
  local head_sha="$2"
  cat <<EOF
동일 ci-red 가 main 에서 다시 관측되었습니다.

- run: $run_url
- head: \`$head_sha\`
EOF
}

comment_for_recovery() {
  local run_url="$1"
  cat <<EOF
자동 회복 확인: 해당 ci-red 식별자가 main 에서 2회 연속 green 이었습니다.

- recovery run: $run_url
EOF
}

sync_issue_card_now() {
  local repo="$1"
  local api_base curl_config status

  api_base="$(api_base_url)"
  [[ -n "$api_base" ]] || return 0

  require_cmd curl

  curl_config=(
    --silent
    --show-error
    --output /dev/null
    --write-out '%{http_code}'
    --request POST
  )
  if [[ -n "${AGENTDESK_API_TOKEN-}" ]]; then
    curl_config+=(--header "Authorization: Bearer ${AGENTDESK_API_TOKEN}")
  fi

  if [[ "${NIGHTLY_SYNC-}" == 1 ]]; then
    curl_config+=(--connect-timeout 5 --max-time 15)
  fi

  status="$(
    curl \
      "${curl_config[@]}" \
      "${api_base}/api/github/repos/${repo}/sync"
  )" || {
    echo "warn: failed to invoke immediate AgentDesk GitHub sync for ${repo}" >&2
    return 0
  }

  if [[ "$status" -lt 200 || "$status" -ge 300 ]]; then
    echo "warn: immediate AgentDesk GitHub sync for ${repo} returned HTTP ${status}" >&2
  fi
}

create_ci_issue() {
  local mode="$1" repo="$2" agent="${AGENTDESK_CI_TRIAGE_AGENT_ID:-}"
  local -a labels=(--label ci-red)
  shift 2
  ensure_label "$mode" "$repo" ci-red B60205 "Main branch CI red triage issue"
  if [[ "$agent" =~ ^[A-Za-z0-9][A-Za-z0-9._-]{0,43}$ ]]; then
    ensure_label "$mode" "$repo" "agent:$agent" 1D76DB "Assigned to $agent"
    labels+=(--label "agent:$agent")
  fi
  gh issue create --repo "$repo" "$@" "${labels[@]}" >/dev/null
}

create_or_comment_issue() {
  local repo="$1" identifier="$2" run_url="$3" head_sha="$4"
  local number job_url log_path body

  number="$(lookup_open_issue_by_identifier "$identifier")"
  if [[ -n "$number" ]]; then
    gh issue comment "$number" --repo "$repo" --body "$(comment_for_repeat_failure "$run_url" "$head_sha")" >/dev/null
    sync_issue_card_now "$repo"
    return 0
  fi

  job_url="$(lookup_current_meta_field "$identifier" 4)"
  log_path="$(lookup_current_meta_field "$identifier" 5)"
  body="$(build_issue_body "$identifier" "$run_url" "$head_sha" "$job_url" "$log_path")"

  create_ci_issue main "$repo" --title "$MAIN_TITLE" --body "$body"
  sync_issue_card_now "$repo"
}

close_recovered_issue() {
  local repo="$1"
  local identifier="$2"
  local run_url="$3"
  local number body filled

  number="$(lookup_open_issue_by_identifier "$identifier")"
  [[ -n "$number" ]] || return 0

  body="$(gh issue view "$number" --repo "$repo" --json body --jq .body)"
  filled="$(sed -E \
    -e 's/^- \[ \] (해당 검사가 두 번 연속 통과합니다\.)/- [x] \1/' \
    -e 's/^완료 기준 1개 중 0개 끝남/완료 기준 1개 중 1개 끝남/' <<<"$body")"
  [[ "$filled" == "$body" ]] || gh issue edit "$number" --repo "$repo" --body "$filled" >/dev/null

  gh issue comment "$number" --repo "$repo" --body "$(comment_for_recovery "$run_url")" >/dev/null
  gh issue close "$number" --repo "$repo" >/dev/null
}

validate_triage_event() {
  local event_path="$1"
  jq -e '
    .repository.full_name | type == "string" and length > 0
  ' "$event_path" >/dev/null
  jq -e '
    def positive_integer: type == "number" and . > 0 and . == floor;
    (.workflow_run.head_repository.full_name | type == "string" and length > 0) and
    (.workflow_run.id | positive_integer) and
    (.workflow_run.run_attempt | positive_integer) and
    (.workflow_run.workflow_id | positive_integer) and
    (.workflow_run.head_sha | type == "string" and test("^[0-9a-f]{40}$")) and
    (.workflow_run.conclusion | type == "string" and length > 0)
  ' "$event_path" >/dev/null
}

# Names the failed jobs so a new failure stays visible under a standing red; best-effort, never fatal.
nightly_failed_jobs() {
  local repo="$1" run_id="$2" attempt="$3" pages listed
  if pages="$(gh api "/repos/$repo/actions/runs/$run_id/attempts/$attempt/jobs?per_page=100" --paginate)" &&
    listed="$(jq -sre '
      if length > 0 and all(.[]; type == "object" and (.jobs | type == "array")) then [.[].jobs[]]
      else error("invalid job pages") end |
      map(select(type == "object" and (.name | type == "string") and
        (.conclusion | type == "string") and
        (.conclusion | IN("success", "skipped", "neutral") | not))) |
      if length == 0 then "- Failed jobs: none listed" else
        "- Failed jobs:", (.[] | "  - \(.name): \(.conclusion)" +
          ([.steps[]? | select(.conclusion == "failure") | .name | strings] |
            if length > 0 then " (step: \(join(", ")))" else "" end))
      end
    ' <<<"$pages")"; then
    printf '%s\n' "$listed"
  else
    printf '%s\n' '- Failed jobs: unavailable (see the run)'
  fi
}

# The newest recorded `fail` or `green` nightly marker as "run attempt", or nothing.
series_latest_marker() {
  local repo="$1" kind="$2" docs="$3"
  jq -r --arg prefix "$series_prefix:" --arg repo "$repo:" --arg kind "$kind" '
    [.[] | split("\n")[] | select(startswith($prefix) and endswith(" -->")) |
      ltrimstr($prefix) | rtrimstr(" -->") |
      if startswith("green:") then {kind: "green", rest: ltrimstr("green:")}
      else {kind: "fail", rest: ltrimstr("latest:")} end |
      select(.kind == $kind and (.rest | startswith($repo))) |
      .rest | ltrimstr($repo) | split(":") |
      select(length == 2 and all(.[]; test("^[0-9]+$"))) | map(tonumber)] |
    max // empty | "\(.[0]) \(.[1])"
  ' <<<"$docs"
}

# True when run/attempt $1/$2 is newer than $3/$4; run ids grow with creation time.
series_is_newer() {
  (( $1 > $3 || ($1 == $3 && $2 > $4) ))
}

# Counts this failure and the failed nightly runs on main before it, back to the last success.
nightly_streak() {
  local repo="$1" workflow_id="$2" run_id="$3" runs line
  if runs="$(gh api "/repos/$repo/actions/workflows/$workflow_id/runs?branch=main&status=completed&per_page=100")" &&
    line="$(jq -re --argjson id "$run_id" '
      if (.workflow_runs | type) == "array" and
        all(.workflow_runs[]; (.id | type) == "number" and (.event | type) == "string" and
          (.conclusion | type) == "string") then .workflow_runs
      else error("invalid run page") end |
      map(select(.id < $id and (.event == "schedule" or .event == "workflow_dispatch"))) |
      sort_by(-.id) | map(.conclusion |
        if . == "success" then "pass"
        elif IN("cancelled", "skipped", "neutral") then "skip"
        elif IN("failure", "timed_out", "startup_failure") then "fail"
        else "unknown" end) | map(select(. != "skip")) |
      (map(. == "pass") | index(true)) as $green |
      if any((if $green == null then . else .[:$green] end)[]; . == "unknown") then
        error("unsupported run conclusion")
      elif $green == null then "at least \(length + 1) (no earlier success in the last 100 runs)"
      else "\($green + 1)" end
    ' <<<"$runs")"; then
    printf '%s\n' "- Consecutive failed nightly runs on main: $line"
  else
    printf '%s\n' '- Consecutive failed nightly runs on main: unavailable'
  fi
}

# A passing nightly closes the open canonical issue unless a newer failure is already recorded.
series_recover() {
  local repo="$1" event_path="$2" number="$3" docs="$4" run_id attempt green latest fail_run fail_attempt
  run_id="$(jq -r '.workflow_run.id' "$event_path")"
  attempt="$(jq -r '.workflow_run.run_attempt' "$event_path")"
  green="${series_prefix}:green:${repo}:${run_id}:${attempt} -->"
  latest="$(series_latest_marker "$repo" fail "$docs")"
  read -r fail_run fail_attempt <<<"$latest"
  if [[ -n "$latest" ]] && series_is_newer "$fail_run" "$fail_attempt" "$run_id" "$attempt"; then
    echo "$series pass $run_id/$attempt predates the recorded failure $latest; issue left open"
    return 0
  fi
  # A replay after the comment landed but the close failed only closes.
  if ! jq -e --arg marker "$green" 'any(.[]; split("\n") | index($marker) != null)' <<<"$docs" >/dev/null; then
    {
      printf '%s\n\n' "$green"
      printf '%s passed on main; closing until its next failure.\n\n' "$series"
      printf '%s\n' "- Run: https://github.com/$repo/actions/runs/$run_id/attempts/$attempt"
      printf '%s\n' "- Head: $tested_head"
    } >"$TMP_DIR/nightly-green.md"
    gh issue comment "$number" --repo "$repo" --body-file "$TMP_DIR/nightly-green.md" >/dev/null
  fi
  gh issue close "$number" --repo "$repo" >/dev/null
  NIGHTLY_SYNC=1 sync_issue_card_now "$repo"
}

# A pass on a closed canonical issue rewrites one body marker for the newest pass, so an older
# failure handled later cannot reopen it. A body edit adds no comment and sends no notification.
series_note_pass() {
  local repo="$1" event_path="$2" number="$3" body="$4" docs="$5" run_id attempt kind latest run att
  run_id="$(jq -r '.workflow_run.id' "$event_path")"
  attempt="$(jq -r '.workflow_run.run_attempt' "$event_path")"
  for kind in fail green; do
    latest="$(series_latest_marker "$repo" "$kind" "$docs")"
    read -r run att <<<"$latest"
    if [[ -n "$latest" ]] && ! series_is_newer "$run_id" "$attempt" "$run" "$att"; then
      echo "$series pass $run_id/$attempt is not newer than the recorded $kind $latest; no write"
      return 0
    fi
  done
  jq -nr --arg body "$body" --arg prefix "$series_prefix:green:" --arg stem "$series_prefix" --arg ns "$namespace" \
    --arg green "${series_prefix}:green:${repo}:${run_id}:${attempt} -->" '
    [$body | split("\n")[] | select(startswith($prefix) | not)] as $lines |
    ($lines|index($ns)) as $pos |
    if ($lines[:$pos] | map(select(.=="<details>" or .=="</details>")) | last) == "<details>" then
      if ($lines[$pos:] | index("</details>")) == null then error("unclosed details") else
        $lines[:$pos+1] + [$green] + $lines[$pos+1:] end
    else
      ($lines | map(select(startswith($stem) | not))) +
      ["<details>","<summary>자세한 내용</summary>",""] +
      [$ns,$green] + ($lines | map(select(startswith($stem+":")))) +
      ["","</details>"]
    end | join("\n")
  ' >"$TMP_DIR/nightly-closed-body.md"
  gh issue edit "$number" --repo "$repo" --body-file "$TMP_DIR/nightly-closed-body.md" >/dev/null
}

series_triage() {
  local repo="$1" event_path="$2" issues candidates count number state body comments marker run_id attempt
  local conclusion docs='[]' newer_green=0 green green_run green_attempt
  local series prefix_name series_label title old_title tested_head result sha_marker latest fail_run fail_attempt
  series="$(jq -r '.workflow_run.name' "$event_path")"
  conclusion="$(jq -r '.workflow_run.conclusion' "$event_path")"
  tested_head="$(jq -r '.workflow_run.head_sha' "$event_path")"
  if [[ "$series" == 'CI Platform' ]]; then
    title="$PLATFORM_TITLE"; old_title="$title"; prefix_name=platform; series_label='배포 후보의 Windows 검사'
    [[ "$conclusion" == startup_failure ]] || tested_head="$(python3 "$SCRIPT_DIR/ci/platform_candidate.py" head)"
  else
    title="$NIGHTLY_TITLE"; old_title="$OLD_NIGHTLY_TITLE"; prefix_name=nightly; series_label='야간 검사'
  fi
  local series_prefix="<!-- agentdesk:ci-${prefix_name}:main"
  local namespace="$series_prefix -->"
  run_id="$(jq -r '.workflow_run.id' "$event_path")"
  attempt="$(jq -r '.workflow_run.run_attempt' "$event_path")"
  if [[ "$prefix_name" == platform && "$conclusion" != startup_failure ]]; then
    result="$(python3 "$SCRIPT_DIR/ci/platform_candidate.py" result "$run_id" "$attempt")"
    case "$result" in
      skipped) [[ "$conclusion" != success ]] || return 0 ;;
      cancelled|neutral) return 0 ;;
      not_run) [[ "$conclusion" == success ]] && return 0; return 1 ;;
      success) [[ "$conclusion" == success ]] || return 0 ;;
      failure|timed_out|startup_failure) [[ "$conclusion" != success ]] || return 1 ;;
      *) echo 'unknown Windows job outcome' >&2; return 1 ;;
    esac
  fi
  sha_marker="${series_prefix}:sha:${tested_head} -->"
  marker="${series_prefix}:${repo}:${run_id}:${attempt} -->"
  # Capture every page before inspecting it: a partial/failed read must not create an issue.
  issues="$(gh api "/repos/$repo/issues?state=all&labels=ci-red&per_page=100" --paginate)"
  candidates="$(jq -sce --arg title "$title" --arg old "$old_title" --arg ns "$namespace" '
    def valid_issue:
      type == "object" and
      (.number | type == "number" and . > 0 and . == floor) and
      (.title | type == "string" and length > 0) and
      (.state == "open" or .state == "closed") and
      has("body") and (.body == null or (.body | type == "string")) and
      ((has("pull_request") | not) or (.pull_request | type == "object"));
    if length > 0 and all(.[]; type == "array") then add else error("invalid issue pages") end |
    if all(.[]; valid_issue) then . else error("invalid issue record") end |
    map(select(has("pull_request") | not) | .body |= ((. // "") | gsub("\r\n"; "\n")) |
      select(.title == $title or .title == $old or
      ((.body // "" | split("\n")) | index($ns))))
  ' <<<"$issues")"
  count="$(jq length <<<"$candidates")"
  if (( count > 1 )); then
    echo "ambiguous canonical $series issues; reconcile manually" >&2
    return 1
  fi
  if (( count == 1 )); then
    if ! jq -e --arg title "$title" --arg old "$old_title" --arg ns "$namespace" '
      .[0] | (.title == $title or .title == $old) and ((.body // "" | split("\n")) | map(select(. == $ns)) | length == 1)
    ' <<<"$candidates" >/dev/null; then
      echo "incomplete canonical $series identity; reconcile manually" >&2
      return 1
    fi
    # Already validated as a positive integral number; render it the way gh parses issue
    # arguments, so an integral decimal spelling such as 7.0 reaches the CLI as 7.
    number="$(jq -r '.[0].number | floor' <<<"$candidates")"
    state="$(jq -r '.[0].state' <<<"$candidates")"
    body="$(jq -r '.[0].body' <<<"$candidates")"
    comments="$(gh api "/repos/$repo/issues/$number/comments?per_page=100" --paginate)"
    comments="$(jq -sce 'if length > 0 and all(.[]; type == "array") then add
      else error("invalid comment pages") end |
      if all(.[]; .body | type == "string") then . else error("invalid comment") end' <<<"$comments")"
    docs="$(jq -c --arg body "$body" '[$body, (.[].body | gsub("\r\n"; "\n"))]' <<<"$comments")"
  fi
  if [[ "$conclusion" == success ]]; then
    if (( count == 1 )) && [[ "$state" == open ]]; then
      series_recover "$repo" "$event_path" "$number" "$docs"
    elif (( count == 1 )); then
      series_note_pass "$repo" "$event_path" "$number" "$body" "$docs"
    fi
    return 0
  fi
  if jq -e --arg marker "$marker" 'any(.[]; split("\n") | index($marker) != null)' <<<"$docs" >/dev/null; then
    echo "$series failure already recorded: $run_id/$attempt"
    return 0
  fi
  # A late failure older than a recorded pass is kept on the record but does not reopen.
  green="$(series_latest_marker "$repo" green "$docs")"
  read -r green_run green_attempt <<<"$green"
  if [[ -n "$green" ]] && series_is_newer "$green_run" "$green_attempt" "$run_id" "$attempt"; then
    newer_green=1
  fi
  if [[ "$prefix_name" == platform ]] && jq -e --arg m "$sha_marker" 'any(.[]; split("\n") | index($m) != null)' <<<"$docs" >/dev/null; then
    latest="$(series_latest_marker "$repo" fail "$docs")"
    read -r fail_run fail_attempt <<<"$latest"
    if [[ -n "$latest" ]] && ! series_is_newer "$run_id" "$attempt" "$fail_run" "$fail_attempt"; then return 0; fi
    if [[ "$state" == closed ]] && (( ! newer_green )); then
      gh issue reopen "$number" --repo "$repo" >/dev/null
      NIGHTLY_SYNC=1 sync_issue_card_now "$repo"
    fi
    jq -nr --arg body "$body" --arg ns "$namespace" --arg p "$series_prefix:latest:" --arg m "$repo:$run_id:$attempt -->" '
      $body | split("\n") | map(select(startswith($p) | not)) |
      map(if . == $ns then ., ($p+$m) else . end) | join("\n")
    ' >"$TMP_DIR/repeated-head.md"
    gh issue edit "$number" --repo "$repo" --body-file "$TMP_DIR/repeated-head.md" >/dev/null
    return 0
  fi
  {
    if (( count == 0 )); then
      cat <<EOF
${series_label}에서 실패한 작업을 다시 확인합니다.

## 왜 하나요
평소에 실행하지 않는 검사에서 문제가 발견됐습니다.

## 무엇이 달라지나요
- 실패한 작업의 원인을 해결합니다.

## 완료 기준
- [ ] 새 ${series_label}가 끝까지 통과합니다.

<details>
<summary>자세한 내용</summary>

EOF
    fi
    printf '%s\n%s\n\n' "$namespace" "$marker"
    printf '%s completed with failure on main. Runner shutdowns are included without a streak threshold.\n\n' "$series"
    printf '%s\n' "- Run: https://github.com/$repo/actions/runs/$run_id/attempts/$attempt"
    printf '%s\n' "- Event: $(jq -r '.workflow_run.event' "$event_path")"
    printf '%s\n' "- Head: $tested_head"
    if [[ "$prefix_name" == platform ]]; then
      printf '%s\n' "$sha_marker"
      python3 "$SCRIPT_DIR/ci/platform_candidate.py" report "$run_id" "$attempt" "$tested_head"
    else
      nightly_streak "$repo" "$(jq -r '.workflow_run.workflow_id' "$event_path")" "$run_id"
      nightly_failed_jobs "$repo" "$run_id" "$attempt"
    fi
    if (( newer_green )); then
      printf '%s\n' '- A newer run already passed, so this record does not reopen the issue.'
    fi
    printf '\nGitHub records the failure; AgentDesk immediate sync is best-effort.\n'
    if (( count == 0 )); then printf '\n</details>\n'; fi
  } >"$TMP_DIR/nightly-body.md"
  if (( count == 0 )); then
    create_ci_issue series "$repo" --title "$title" --body-file "$TMP_DIR/nightly-body.md"
  else
    if [[ "$state" == closed ]] && (( ! newer_green )); then
      gh issue reopen "$number" --repo "$repo" >/dev/null
    fi
    gh issue comment "$number" --repo "$repo" --body-file "$TMP_DIR/nightly-body.md" >/dev/null
  fi
  NIGHTLY_SYNC=1 sync_issue_card_now "$repo"
}

run_triage() {
  require_cmd gh
  require_cmd jq

  if [[ -n "${GITHUB_TOKEN-}" && -z "${GH_TOKEN-}" ]]; then
    export GH_TOKEN="$GITHUB_TOKEN"
  fi

  local repo event_path workflow_name workflow_id current_run_id head_branch current_run_url head_sha current_run_conclusion previous_runs_json previous_run_id previous_run_conclusion identifier
  local streak_idx streak_ok infra_streak_possible _rid
  local -a prior_run_ids=()
  repo="${GITHUB_REPOSITORY:-}"
  event_path="${GITHUB_EVENT_PATH:-}"

  if [[ -z "$repo" || -z "$event_path" ]]; then
    echo "GITHUB_REPOSITORY and GITHUB_EVENT_PATH are required" >&2
    exit 1
  fi

  validate_triage_event "$event_path"
  if ! jq -e --arg repo "$repo" '
    .repository.full_name == $repo and .workflow_run.head_repository.full_name == $repo and
    .action == "completed" and .workflow_run.status == "completed" and
    .workflow_run.head_branch == "main" and
    ((.workflow_run.name == "CI Main" and
      (.workflow_run.event == "push" or .workflow_run.event == "workflow_dispatch")) or
     (.workflow_run.name == "CI Nightly" and
      (.workflow_run.event == "schedule" or .workflow_run.event == "workflow_dispatch")) or
     (.workflow_run.name == "CI Platform" and
      (.workflow_run.event == "workflow_run" or .workflow_run.event == "workflow_dispatch")))
  ' "$event_path" >/dev/null; then
    echo 'skip: untrusted or ineligible workflow_run' >&2
    return 0
  fi
  if [[ "$(jq -r '.workflow_run.name' "$event_path")" != 'CI Main' ]]; then
    case "$(jq -r '.workflow_run.conclusion' "$event_path")" in
      failure | success) series_triage "$repo" "$event_path" ;;
      startup_failure | timed_out)
        if [[ "$(jq -r '.workflow_run.name' "$event_path")" == "CI Platform" ]]; then series_triage "$repo" "$event_path"; fi ;;
    esac
    return 0
  fi

  workflow_name="$(jq -r '.workflow_run.name // empty' "$event_path")"
  workflow_id="$(jq -r '.workflow_run.workflow_id // empty' "$event_path")"
  current_run_id="$(jq -r '.workflow_run.id // empty' "$event_path")"
  head_branch="$(jq -r '.workflow_run.head_branch // empty' "$event_path")"
  current_run_url="$(jq -r '.workflow_run.html_url // empty' "$event_path")"
  head_sha="$(jq -r '.workflow_run.head_sha // empty' "$event_path")"
  current_run_conclusion="$(jq -r '.workflow_run.conclusion // empty' "$event_path")"

  if [[ "$workflow_name" != "CI Main" || "$head_branch" != "main" ]]; then
    echo "skip: workflow_run is not CI Main on main" >&2
    exit 0
  fi

  previous_runs_json="$(gh api "/repos/$repo/actions/workflows/$workflow_id/runs?branch=main&status=completed&per_page=5")"
  previous_run_id="$(
    jq -r --arg current_run_id "$current_run_id" '
      .workflow_runs
      | map(select((.id | tostring) != $current_run_id))
      | map(select(.conclusion != "cancelled"))
      | .[0].id // empty
    ' <<<"$previous_runs_json"
  )"
  previous_run_conclusion="$(
    jq -r --arg current_run_id "$current_run_id" '
      .workflow_runs
      | map(select((.id | tostring) != $current_run_id))
      | map(select(.conclusion != "cancelled"))
      | .[0].conclusion // empty
    ' <<<"$previous_runs_json"
  )"

  # #4245: ordered list of prior (non-current, non-cancelled) run ids, newest
  # first — prior_run_ids[0] is `previous`. Used by the persistent-infra streak
  # check to look back over SIGTERM_ESCALATION_STREAK-1 runs. Built with a read
  # loop rather than `mapfile` for bash 3.2 (macOS) portability.
  while IFS= read -r _rid; do
    [[ -n "$_rid" ]] || continue
    prior_run_ids+=("$_rid")
  done < <(
    jq -r --arg current_run_id "$current_run_id" '
      .workflow_runs
      | map(select((.id | tostring) != $current_run_id))
      | map(select(.conclusion != "cancelled"))
      | .[].id // empty
    ' <<<"$previous_runs_json"
  )

  if [[ -z "$previous_run_id" ]]; then
    echo "skip: no previous CI Main run on main to compare against" >&2
    exit 0
  fi

  load_open_issues "$repo"

  if [[ "$current_run_conclusion" == "failure" ]]; then
    collect_failed_identifiers "current" "$repo" "$current_run_id"
    collect_failed_identifiers "previous" "$repo" "$previous_run_id"

    while IFS= read -r identifier; do
      [[ -n "$identifier" ]] || continue
      if file_has_exact_line "$PREVIOUS_IDS_FILE" "$identifier"; then
        create_or_comment_issue "$repo" "$identifier" "$current_run_url" "$head_sha"
      fi
    done <"$CURRENT_IDS_FILE"

    # #4245: persistent-SIGTERM escalation. current + previous infra sets are
    # already populated (collect_failed_identifiers above records onto the
    # `infra::job::…` track when it skips a pure infra termination). We only have a
    # streak to evaluate when at least SIGTERM_ESCALATION_STREAK-1 prior runs are
    # known; otherwise history is too short to distinguish flake from regression
    # and the anti-flake skip stands. Gather the remaining (STREAK-2) older prior
    # runs' infra sets on demand, then promote an infra identifier only when it is
    # present in the current run AND every one of the STREAK-1 prior runs.
    #
    # Cost guard (codex r1): the older-run lookback costs extra API calls
    # (/actions/runs/<older>/jobs + per-job logs), so it must not fire on history
    # length alone — an ordinary real-failure run has no infra candidates and must
    # never touch older runs. Enter the lookback only when a streak is still
    # possible: (a) the current run recorded at least one `infra::job::…`
    # candidate AND (b) at least one of those candidates was also a pure infra
    # termination in the previous run. Otherwise every candidate is already dead
    # at streak length 2 and older history cannot change the outcome.
    touch "$TMP_DIR/infra-ids-${current_run_id}.txt"
    touch "$TMP_DIR/infra-ids-${previous_run_id}.txt"
    infra_streak_possible=0
    while IFS= read -r identifier; do
      [[ -n "$identifier" ]] || continue
      if file_has_exact_line "$TMP_DIR/infra-ids-${previous_run_id}.txt" "$identifier"; then
        infra_streak_possible=1
        break
      fi
    done <"$TMP_DIR/infra-ids-${current_run_id}.txt"

    if [[ "$infra_streak_possible" == "1" ]] && (( SIGTERM_ESCALATION_STREAK >= 2 )) && (( ${#prior_run_ids[@]} >= SIGTERM_ESCALATION_STREAK - 1 )); then
      for (( streak_idx = 1; streak_idx <= SIGTERM_ESCALATION_STREAK - 2; streak_idx++ )); do
        collect_infra_identifiers_only "$repo" "${prior_run_ids[streak_idx]}"
      done

      # Guarantee every track file exists so grep/read never trip under `set -e`
      # when a run contributed zero infra terminations.
      for (( streak_idx = 1; streak_idx <= SIGTERM_ESCALATION_STREAK - 2; streak_idx++ )); do
        touch "$TMP_DIR/infra-ids-${prior_run_ids[streak_idx]}.txt"
      done

      while IFS= read -r identifier; do
        [[ -n "$identifier" ]] || continue
        streak_ok=1
        for (( streak_idx = 0; streak_idx <= SIGTERM_ESCALATION_STREAK - 2; streak_idx++ )); do
          if ! file_has_exact_line "$TMP_DIR/infra-ids-${prior_run_ids[streak_idx]}.txt" "$identifier"; then
            streak_ok=0
            break
          fi
        done
        if [[ "$streak_ok" == "1" ]]; then
          create_or_comment_issue "$repo" "$identifier" "$current_run_url" "$head_sha"
        fi
      done <"$TMP_DIR/infra-ids-${current_run_id}.txt"
    fi
  fi

  if [[ "$current_run_conclusion" == "success" && "$previous_run_conclusion" == "success" ]]; then
    collect_passed_identifiers "current" "$repo" "$current_run_id"
    collect_passed_identifiers "previous" "$repo" "$previous_run_id"

    while IFS= read -r identifier; do
      [[ -n "$identifier" ]] || continue
      if file_has_exact_line "$CURRENT_PASSED_IDS_FILE" "$identifier" && file_has_exact_line "$PREVIOUS_PASSED_IDS_FILE" "$identifier"; then
        close_recovered_issue "$repo" "$identifier" "$current_run_url"
      fi
    done < <(cut -f1 "$OPEN_ISSUES_FILE")
  fi
}

assert_contains() {
  local needle="$1"
  local path="$2"
  if ! grep -F -q -- "$needle" "$path"; then
    echo "assertion failed: missing '$needle' in $path" >&2
    exit 1
  fi
}

install_mock_gh() {
  local scenario_dir="$1"
  cat >"$scenario_dir/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail

scenario_dir="$(cd "$(dirname "$0")" && pwd)"
log_path="$scenario_dir/gh.log"
printf '%s\n' "$*" >>"$log_path"

cmd="${1-}"
sub="${2-}"

if [[ "$cmd" == "label" && "$sub" == "create" ]]; then
  exit 0
fi

if [[ "$cmd" == "api" ]]; then
  endpoint="${2-}"
  if [[ -d "$scenario_dir/platform" ]]; then
    case "$endpoint" in
      '/repos/test/repo/issues?state=all&labels=ci-red&per_page=100') cat "$scenario_dir/open-issues.json" ;;
      '/repos/test/repo/issues/7/comments?per_page=100') echo '[]' ;;
      /repos/test/repo/actions/workflows/ci-platform.yml/runs\?*) cat "$scenario_dir/history.json" ;;
      /repos/test/repo/actions/runs/*/attempts/*/jobs\?*) id="${endpoint#*/runs/}"; cat "$scenario_dir/jobs-${id%%/*}.json" ;;
      /repos/test/repo/compare/*) id="${endpoint#*...}"; jq --arg head "${id%%\?*}" '.commits[-1].sha=$head' "$scenario_dir/compare.json" ;;
      *) echo "unexpected platform fixture: $endpoint" >&2; exit 1 ;;
    esac
    exit 0
  fi
  if [[ "$endpoint" == "/repos/test/repo/actions/workflows/1/runs?branch=main&status=completed&per_page=5" ]]; then
    cat "$scenario_dir/workflow-runs.json"
    exit 0
  fi
  if [[ "$endpoint" == "/repos/test/repo/actions/runs/200/jobs?per_page=100" ]]; then
    cat "$scenario_dir/current-jobs.json"
    exit 0
  fi
  if [[ "$endpoint" == "/repos/test/repo/actions/runs/199/jobs?per_page=100" ]]; then
    cat "$scenario_dir/previous-jobs.json"
    exit 0
  fi
  if [[ "$endpoint" == "/repos/test/repo/actions/runs/198/jobs?per_page=100" ]]; then
    cat "$scenario_dir/previous2-jobs.json"
    exit 0
  fi
fi

if [[ "$cmd" == "run" && "$sub" == "view" ]]; then
  run_id="${3-}"
  job_id=""
  prev=""
  for arg in "$@"; do
    if [[ "$prev" == "--job" ]]; then
      job_id="$arg"
      break
    fi
    prev="$arg"
  done
  cat "$scenario_dir/log-${run_id}-${job_id}.txt"
  exit 0
fi

if [[ "$cmd" == "issue" ]]; then
  if [[ -d "$scenario_dir/platform" && ( "$sub" == create || "$sub" == comment || "$sub" == edit ) ]]; then
    args=("$@")
    for ((i=0; i<${#args[@]}-1; i++)); do
      if [[ "${args[i]}" == --body-file ]]; then cp "${args[i+1]}" "$scenario_dir/body-$sub.md"; fi
    done
  fi
  case "$sub" in
    list) cat "$scenario_dir/open-issues.json"; exit 0 ;;
    view) jq -r --arg n "$3" '.[] | select((.number | tostring) == $n) | .body // ""' "$scenario_dir/open-issues.json"; exit 0 ;;
    create) printf '%s\n' "$*" >"$scenario_dir/issue-create.txt"; exit 0 ;;
    edit | comment | close) printf '%s\n' "$*" >>"$scenario_dir/issue-$sub.txt"; exit 0 ;;
  esac
fi

echo "unexpected gh args: $*" >&2
exit 1
EOF
  chmod +x "$scenario_dir/gh"
}

install_mock_curl() {
  local scenario_dir="$1"
  cat >"$scenario_dir/curl" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail

scenario_dir="$(cd "$(dirname "$0")" && pwd)"
printf '%s\n' "$*" >>"$scenario_dir/curl.log"

url="${*: -1}"
status="${MOCK_CURL_STATUS:-200}"
if [[ -n "${MOCK_CURL_FAIL-}" ]]; then
  exit 1
fi

if [[ "$url" == "https://agentdesk.example/api/github/repos/test/repo/sync" ]]; then
  printf '%s' "$status"
  exit 0
fi

echo "unexpected curl args: $*" >&2
exit 1
EOF
  chmod +x "$scenario_dir/curl"
}

write_event_payload() {
  local path="$1"
  cat >"$path" <<'EOF'
{
  "action": "completed",
  "repository": {"full_name": "test/repo"},
  "workflow_run": {
    "head_repository": {"full_name": "test/repo"},
    "status": "completed", "event": "push", "run_attempt": 1,
    "name": "CI Main",
    "workflow_id": 1,
    "id": 200,
    "head_branch": "main",
    "conclusion": "failure",
    "html_url": "https://example.com/runs/200",
    "head_sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
  }
}
EOF
}

write_success_event_payload() {
  local path="$1"
  cat >"$path" <<'EOF'
{
  "action": "completed",
  "repository": {"full_name": "test/repo"},
  "workflow_run": {
    "head_repository": {"full_name": "test/repo"},
    "status": "completed", "event": "push", "run_attempt": 1,
    "name": "CI Main",
    "workflow_id": 1,
    "id": 200,
    "head_branch": "main",
    "conclusion": "success",
    "html_url": "https://example.com/runs/200",
    "head_sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
  }
}
EOF
}

write_cancelled_event_payload() {
  local path="$1"
  cat >"$path" <<'EOF'
{
  "action": "completed",
  "repository": {"full_name": "test/repo"},
  "workflow_run": {
    "head_repository": {"full_name": "test/repo"},
    "status": "completed", "event": "push", "run_attempt": 1,
    "name": "CI Main",
    "workflow_id": 1,
    "id": 200,
    "head_branch": "main",
    "conclusion": "cancelled",
    "html_url": "https://example.com/runs/200",
    "head_sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
  }
}
EOF
}

run_triage_fixture() {
  local scenario_dir="$1"
  PATH="$scenario_dir:$PATH" \
    GITHUB_REPOSITORY="test/repo" \
    GITHUB_EVENT_PATH="$scenario_dir/event.json" \
    GH_TOKEN="test-token" \
    bash "$0"
}

scenario_two_run_failure_creates_issue() {
  local scenario_dir="$TMP_DIR/selftest-create"
  mkdir -p "$scenario_dir"
  install_mock_gh "$scenario_dir"
  write_event_payload "$scenario_dir/event.json"
  cat >"$scenario_dir/workflow-runs.json" <<'EOF'
{"workflow_runs":[{"id":200,"conclusion":"failure"},{"id":199,"conclusion":"failure"}]}
EOF
  cat >"$scenario_dir/current-jobs.json" <<'EOF'
{"jobs":[{"id":301,"name":"PostgreSQL tests","conclusion":"failure","html_url":"https://example.com/jobs/301"}]}
EOF
  cat >"$scenario_dir/previous-jobs.json" <<'EOF'
{"jobs":[{"id":302,"name":"PostgreSQL tests","conclusion":"failure","html_url":"https://example.com/jobs/302"}]}
EOF
  cat >"$scenario_dir/log-200-301.txt" <<'EOF'
test server::routes::routes_tests::postgres_force_transition_to_ready_cleans_up_live_state ... FAILED
EOF
  cat >"$scenario_dir/log-199-302.txt" <<'EOF'
test server::routes::routes_tests::postgres_force_transition_to_ready_cleans_up_live_state ... FAILED
EOF
  echo '[]' >"$scenario_dir/open-issues.json"

  run_triage_fixture "$scenario_dir"

  assert_contains "--title $MAIN_TITLE" "$scenario_dir/issue-create.txt"
  assert_contains "CI Main ID: server::routes::routes_tests::postgres_force_transition_to_ready_cleans_up_live_state" "$scenario_dir/issue-create.txt"
  assert_contains "--label ci-red" "$scenario_dir/issue-create.txt"
  assert_contains "--label agent:fixture-ci-agent" "$scenario_dir/issue-create.txt"
}

scenario_new_issue_triggers_immediate_sync() {
  local scenario_dir="$TMP_DIR/selftest-sync-create"
  mkdir -p "$scenario_dir"
  install_mock_gh "$scenario_dir"
  install_mock_curl "$scenario_dir"
  write_event_payload "$scenario_dir/event.json"
  cat >"$scenario_dir/workflow-runs.json" <<'EOF'
{"workflow_runs":[{"id":200,"conclusion":"failure"},{"id":199,"conclusion":"failure"}]}
EOF
  cat >"$scenario_dir/current-jobs.json" <<'EOF'
{"jobs":[{"id":311,"name":"PostgreSQL tests","conclusion":"failure","html_url":"https://example.com/jobs/311"}]}
EOF
  cat >"$scenario_dir/previous-jobs.json" <<'EOF'
{"jobs":[{"id":312,"name":"PostgreSQL tests","conclusion":"failure","html_url":"https://example.com/jobs/312"}]}
EOF
  cat >"$scenario_dir/log-200-311.txt" <<'EOF'
test server::routes::routes_tests::postgres_force_transition_to_ready_cleans_up_live_state ... FAILED
EOF
  cat >"$scenario_dir/log-199-312.txt" <<'EOF'
test server::routes::routes_tests::postgres_force_transition_to_ready_cleans_up_live_state ... FAILED
EOF
  echo '[]' >"$scenario_dir/open-issues.json"

  AGENTDESK_API_URL="https://agentdesk.example" \
    AGENTDESK_API_TOKEN="sync-token" \
    run_triage_fixture "$scenario_dir"

  assert_contains "--request POST --header Authorization: Bearer sync-token https://agentdesk.example/api/github/repos/test/repo/sync" "$scenario_dir/curl.log"
}

scenario_existing_issue_gets_comment_only() {
  local scenario_dir="$TMP_DIR/selftest-comment"
  mkdir -p "$scenario_dir"
  install_mock_gh "$scenario_dir"
  write_event_payload "$scenario_dir/event.json"
  cat >"$scenario_dir/workflow-runs.json" <<'EOF'
{"workflow_runs":[{"id":200,"conclusion":"failure"},{"id":199,"conclusion":"failure"}]}
EOF
  cat >"$scenario_dir/current-jobs.json" <<'EOF'
{"jobs":[{"id":401,"name":"PostgreSQL tests","conclusion":"failure","html_url":"https://example.com/jobs/401"}]}
EOF
  cat >"$scenario_dir/previous-jobs.json" <<'EOF'
{"jobs":[{"id":402,"name":"PostgreSQL tests","conclusion":"failure","html_url":"https://example.com/jobs/402"}]}
EOF
  cat >"$scenario_dir/log-200-401.txt" <<'EOF'
test server::routes::routes_tests::transition_to_done_records_true_negative_in_postgres_review_tuning ... FAILED
EOF
  cat >"$scenario_dir/log-199-402.txt" <<'EOF'
test server::routes::routes_tests::transition_to_done_records_true_negative_in_postgres_review_tuning ... FAILED
EOF
  cat >"$scenario_dir/open-issues.json" <<'EOF'
[{"number":9461,"title":"검사를 복구한다","body":"<details>\n<summary>자세한 내용</summary>\n\nCI Main ID: server::routes::routes_tests::transition_to_done_records_true_negative_in_postgres_review_tuning\n\n</details>"}]
EOF

  run_triage_fixture "$scenario_dir"

  assert_contains "issue comment 9461 --repo test/repo" "$scenario_dir/issue-comment.txt"
  if [[ -f "$scenario_dir/issue-create.txt" ]]; then
    echo "assertion failed: issue create must not run for existing ci-red issue" >&2
    exit 1
  fi
}

scenario_existing_issue_triggers_immediate_sync() {
  local scenario_dir="$TMP_DIR/selftest-sync-comment"
  mkdir -p "$scenario_dir"
  install_mock_gh "$scenario_dir"
  install_mock_curl "$scenario_dir"
  write_event_payload "$scenario_dir/event.json"
  cat >"$scenario_dir/workflow-runs.json" <<'EOF'
{"workflow_runs":[{"id":200,"conclusion":"failure"},{"id":199,"conclusion":"failure"}]}
EOF
  cat >"$scenario_dir/current-jobs.json" <<'EOF'
{"jobs":[{"id":411,"name":"PostgreSQL tests","conclusion":"failure","html_url":"https://example.com/jobs/411"}]}
EOF
  cat >"$scenario_dir/previous-jobs.json" <<'EOF'
{"jobs":[{"id":412,"name":"PostgreSQL tests","conclusion":"failure","html_url":"https://example.com/jobs/412"}]}
EOF
  cat >"$scenario_dir/log-200-411.txt" <<'EOF'
test server::routes::routes_tests::transition_to_done_records_true_negative_in_postgres_review_tuning ... FAILED
EOF
  cat >"$scenario_dir/log-199-412.txt" <<'EOF'
test server::routes::routes_tests::transition_to_done_records_true_negative_in_postgres_review_tuning ... FAILED
EOF
  cat >"$scenario_dir/open-issues.json" <<'EOF'
[{"number":9461,"title":"검사를 복구한다","body":"<details>\n<summary>자세한 내용</summary>\n\nCI Main ID: server::routes::routes_tests::transition_to_done_records_true_negative_in_postgres_review_tuning\n\n</details>"}]
EOF

  AGENTDESK_API_URL="https://agentdesk.example" \
    run_triage_fixture "$scenario_dir"

  assert_contains "--request POST https://agentdesk.example/api/github/repos/test/repo/sync" "$scenario_dir/curl.log"
}

scenario_two_run_green_closes_issue() {
  local scenario_dir="$TMP_DIR/selftest-close"
  mkdir -p "$scenario_dir"
  install_mock_gh "$scenario_dir"
  write_success_event_payload "$scenario_dir/event.json"
  cat >"$scenario_dir/workflow-runs.json" <<'EOF'
{"workflow_runs":[{"id":200,"conclusion":"success"},{"id":199,"conclusion":"success"}]}
EOF
  cat >"$scenario_dir/current-jobs.json" <<'EOF'
{"jobs":[{"id":601,"name":"PostgreSQL tests","conclusion":"success","html_url":"https://example.com/jobs/601"}]}
EOF
  cat >"$scenario_dir/previous-jobs.json" <<'EOF'
{"jobs":[{"id":602,"name":"PostgreSQL tests","conclusion":"success","html_url":"https://example.com/jobs/602"}]}
EOF
  cat >"$scenario_dir/log-200-601.txt" <<'EOF'
test server::routes::routes_tests::force_transition_to_ready_cancels_live_dispatches_and_skips_auto_queue_entries ... ok
EOF
  cat >"$scenario_dir/log-199-602.txt" <<'EOF'
test server::routes::routes_tests::force_transition_to_ready_cancels_live_dispatches_and_skips_auto_queue_entries ... ok
EOF
  cat >"$scenario_dir/open-issues.json" <<'EOF'
[{"number":9462,"title":"[ci-red] server::routes::routes_tests::force_transition_to_ready_cancels_live_dispatches_and_skips_auto_queue_entries 실패 (main)","body":"완료 기준 1개 중 0개 끝남\n\n## 완료 기준\n- [ ] 해당 검사가 두 번 연속 통과합니다."}]
EOF

  run_triage_fixture "$scenario_dir"

  assert_contains "완료 기준 1개 중 1개 끝남" "$scenario_dir/issue-edit.txt"
  assert_contains "[x] 해당 검사가 두 번 연속 통과합니다." "$scenario_dir/issue-edit.txt"
  assert_contains "issue comment 9462 --repo test/repo" "$scenario_dir/issue-comment.txt"
  assert_contains "issue close 9462 --repo test/repo" "$scenario_dir/issue-close.txt"
}

scenario_recovered_infra_job_closes_issue() {
  # #4245: symmetric recovery for the escalation. Once an escalated
  # `infra::job::…` ci-red issue exists, two consecutive green runs of that job
  # (it stopped terminating) must auto-close it — mirroring the normal-identifier
  # recovery. The recovered job here succeeds with no per-test `... ok` line, so
  # the infra recovery record must not depend on a per-test match.
  local scenario_dir="$TMP_DIR/selftest-infra-recover"
  mkdir -p "$scenario_dir"
  install_mock_gh "$scenario_dir"
  write_success_event_payload "$scenario_dir/event.json"
  cat >"$scenario_dir/workflow-runs.json" <<'EOF'
{"workflow_runs":[{"id":200,"conclusion":"success"},{"id":199,"conclusion":"success"}]}
EOF
  cat >"$scenario_dir/current-jobs.json" <<'EOF'
{"jobs":[{"id":651,"name":"Full tests (ubuntu-latest)","conclusion":"success","html_url":"https://example.com/jobs/651"}]}
EOF
  cat >"$scenario_dir/previous-jobs.json" <<'EOF'
{"jobs":[{"id":652,"name":"Full tests (ubuntu-latest)","conclusion":"success","html_url":"https://example.com/jobs/652"}]}
EOF
  cat >"$scenario_dir/log-200-651.txt" <<'EOF'
   Compiling agentdesk v0.1.0 (/home/runner/work/AgentDesk/AgentDesk)
    Finished test profile in 240s
EOF
  cat >"$scenario_dir/log-199-652.txt" <<'EOF'
   Compiling agentdesk v0.1.0 (/home/runner/work/AgentDesk/AgentDesk)
    Finished test profile in 236s
EOF
  cat >"$scenario_dir/open-issues.json" <<'EOF'
[{"number":9471,"title":"[ci-red] infra::job::Full tests (ubuntu-latest) 실패 (main)","body":""}]
EOF

  run_triage_fixture "$scenario_dir"

  assert_contains "issue comment 9471 --repo test/repo" "$scenario_dir/issue-comment.txt"
  assert_contains "issue close 9471 --repo test/repo" "$scenario_dir/issue-close.txt"
}

scenario_main_suffix_rename_keeps_failure_streak() {
  # A main-only job renamed with a " (main)" suffix keeps its triage identity:
  # old-name previous + new-name current red updates the existing issue.
  local scenario_dir="$TMP_DIR/selftest-rename-streak"
  mkdir -p "$scenario_dir"
  install_mock_gh "$scenario_dir"
  write_event_payload "$scenario_dir/event.json"
  cat >"$scenario_dir/workflow-runs.json" <<'EOF'
{"workflow_runs":[{"id":200,"conclusion":"failure"},{"id":199,"conclusion":"failure"}]}
EOF
  cat >"$scenario_dir/current-jobs.json" <<'EOF'
{"jobs":[{"id":661,"name":"High-risk recovery (main)","conclusion":"failure","html_url":"https://example.com/jobs/661"}]}
EOF
  cat >"$scenario_dir/previous-jobs.json" <<'EOF'
{"jobs":[{"id":662,"name":"High-risk recovery","conclusion":"failure","html_url":"https://example.com/jobs/662"}]}
EOF
  echo 'error: could not compile agentdesk (lib) due to 1 previous error' >"$scenario_dir/log-200-661.txt"
  cp "$scenario_dir/log-200-661.txt" "$scenario_dir/log-199-662.txt"
  cat >"$scenario_dir/open-issues.json" <<'EOF'
[{"number":9480,"title":"[ci-red] job::High-risk recovery 실패 (main)","body":""}]
EOF

  run_triage_fixture "$scenario_dir"

  assert_contains "issue comment 9480 --repo test/repo" "$scenario_dir/issue-comment.txt"
  if [[ -f "$scenario_dir/issue-create.txt" ]]; then
    echo "assertion failed: renamed job must not open a second ci-red issue" >&2
    exit 1
  fi
}

scenario_main_suffix_rename_recovery_closes_issues() {
  # Recovery across the same rename closes both the job-level and infra issues.
  local scenario_dir="$TMP_DIR/selftest-rename-recover"
  mkdir -p "$scenario_dir"
  install_mock_gh "$scenario_dir"
  write_success_event_payload "$scenario_dir/event.json"
  cat >"$scenario_dir/workflow-runs.json" <<'EOF'
{"workflow_runs":[{"id":200,"conclusion":"success"},{"id":199,"conclusion":"success"}]}
EOF
  cat >"$scenario_dir/current-jobs.json" <<'EOF'
{"jobs":[{"id":671,"name":"High-risk recovery (main)","conclusion":"success","html_url":"https://example.com/jobs/671"}]}
EOF
  cat >"$scenario_dir/previous-jobs.json" <<'EOF'
{"jobs":[{"id":672,"name":"High-risk recovery","conclusion":"success","html_url":"https://example.com/jobs/672"}]}
EOF
  echo '    Finished test profile in 200s' >"$scenario_dir/log-200-671.txt"
  cp "$scenario_dir/log-200-671.txt" "$scenario_dir/log-199-672.txt"
  cat >"$scenario_dir/open-issues.json" <<'EOF'
[{"number":9481,"title":"[ci-red] job::High-risk recovery 실패 (main)","body":""},{"number":9482,"title":"[ci-red] infra::job::High-risk recovery 실패 (main)","body":""}]
EOF

  run_triage_fixture "$scenario_dir"

  assert_contains "issue close 9481 --repo test/repo" "$scenario_dir/issue-close.txt"
  assert_contains "issue close 9482 --repo test/repo" "$scenario_dir/issue-close.txt"
}

scenario_cancelled_run_does_not_close_issue() {
  local scenario_dir="$TMP_DIR/selftest-cancelled"
  mkdir -p "$scenario_dir"
  install_mock_gh "$scenario_dir"
  write_cancelled_event_payload "$scenario_dir/event.json"
  cat >"$scenario_dir/workflow-runs.json" <<'EOF'
{"workflow_runs":[{"id":200,"conclusion":"cancelled"},{"id":199,"conclusion":"success"}]}
EOF
  cat >"$scenario_dir/current-jobs.json" <<'EOF'
{"jobs":[{"id":701,"name":"PostgreSQL tests","conclusion":"success","html_url":"https://example.com/jobs/701"}]}
EOF
  cat >"$scenario_dir/previous-jobs.json" <<'EOF'
{"jobs":[{"id":702,"name":"PostgreSQL tests","conclusion":"success","html_url":"https://example.com/jobs/702"}]}
EOF
  cat >"$scenario_dir/log-200-701.txt" <<'EOF'
test server::routes::routes_tests::force_transition_to_ready_cancels_live_dispatches_and_skips_auto_queue_entries ... ok
EOF
  cat >"$scenario_dir/log-199-702.txt" <<'EOF'
test server::routes::routes_tests::force_transition_to_ready_cancels_live_dispatches_and_skips_auto_queue_entries ... ok
EOF
  cat >"$scenario_dir/open-issues.json" <<'EOF'
[{"number":9463,"title":"[ci-red] server::routes::routes_tests::force_transition_to_ready_cancels_live_dispatches_and_skips_auto_queue_entries 실패 (main)","body":""}]
EOF

  run_triage_fixture "$scenario_dir"

  if [[ -f "$scenario_dir/issue-create.txt" || -f "$scenario_dir/issue-comment.txt" || -f "$scenario_dir/issue-close.txt" ]]; then
    echo "assertion failed: cancelled run must not mutate ci-red issues" >&2
    exit 1
  fi
}

scenario_skipped_lane_does_not_close_issue() {
  local scenario_dir="$TMP_DIR/selftest-skipped"
  mkdir -p "$scenario_dir"
  install_mock_gh "$scenario_dir"
  write_success_event_payload "$scenario_dir/event.json"
  cat >"$scenario_dir/workflow-runs.json" <<'EOF'
{"workflow_runs":[{"id":200,"conclusion":"success"},{"id":199,"conclusion":"success"}]}
EOF
  echo '{"jobs":[]}' >"$scenario_dir/current-jobs.json"
  echo '{"jobs":[]}' >"$scenario_dir/previous-jobs.json"
  cat >"$scenario_dir/open-issues.json" <<'EOF'
[{"number":9464,"title":"[ci-red] job::High-risk recovery 실패 (main)","body":""}]
EOF

  run_triage_fixture "$scenario_dir"

  if [[ -f "$scenario_dir/issue-create.txt" || -f "$scenario_dir/issue-comment.txt" || -f "$scenario_dir/issue-close.txt" ]]; then
    echo "assertion failed: skipped lane must not count toward recovery" >&2
    exit 1
  fi
}

scenario_single_failure_stays_pending() {
  local scenario_dir="$TMP_DIR/selftest-pending"
  mkdir -p "$scenario_dir"
  install_mock_gh "$scenario_dir"
  write_event_payload "$scenario_dir/event.json"
  cat >"$scenario_dir/workflow-runs.json" <<'EOF'
{"workflow_runs":[{"id":200,"conclusion":"failure"},{"id":199,"conclusion":"success"}]}
EOF
  cat >"$scenario_dir/current-jobs.json" <<'EOF'
{"jobs":[{"id":501,"name":"PostgreSQL tests","conclusion":"failure","html_url":"https://example.com/jobs/501"}]}
EOF
  echo '{"jobs":[]}' >"$scenario_dir/previous-jobs.json"
  cat >"$scenario_dir/log-200-501.txt" <<'EOF'
test server::routes::routes_tests::postgres_force_transition_to_ready_cleans_up_live_state ... FAILED
EOF
  echo '[]' >"$scenario_dir/open-issues.json"

  run_triage_fixture "$scenario_dir"

  if [[ -f "$scenario_dir/issue-create.txt" || -f "$scenario_dir/issue-comment.txt" || -f "$scenario_dir/issue-close.txt" ]]; then
    echo "assertion failed: single failure must stay pending without issue mutation" >&2
    exit 1
  fi
}

scenario_three_gate_failures_produce_distinct_identifiers() {
  # Release-gate triage contract (#1011):
  # Full tests / PostgreSQL tests / High-risk recovery 가 한 run 에 동시에 red
  # 이고 이전 run 에서도 동일하게 red 였다면, 세 gate 모두에 대해 서로 다른
  # identifier + 서로 다른 repro 커맨드를 가진 ci-red 이슈가 생성되어야 한다.
  local scenario_dir="$TMP_DIR/selftest-three-gate"
  mkdir -p "$scenario_dir"
  install_mock_gh "$scenario_dir"
  write_event_payload "$scenario_dir/event.json"
  cat >"$scenario_dir/workflow-runs.json" <<'EOF'
{"workflow_runs":[{"id":200,"conclusion":"failure"},{"id":199,"conclusion":"failure"}]}
EOF
  cat >"$scenario_dir/current-jobs.json" <<'EOF'
{"jobs":[
  {"id":801,"name":"Full tests (ubuntu-latest)","conclusion":"failure","html_url":"https://example.com/jobs/801"},
  {"id":802,"name":"PostgreSQL tests","conclusion":"failure","html_url":"https://example.com/jobs/802"},
  {"id":803,"name":"High-risk recovery","conclusion":"failure","html_url":"https://example.com/jobs/803"}
]}
EOF
  cat >"$scenario_dir/previous-jobs.json" <<'EOF'
{"jobs":[
  {"id":811,"name":"Full tests (ubuntu-latest)","conclusion":"failure","html_url":"https://example.com/jobs/811"},
  {"id":812,"name":"PostgreSQL tests","conclusion":"failure","html_url":"https://example.com/jobs/812"},
  {"id":813,"name":"High-risk recovery","conclusion":"failure","html_url":"https://example.com/jobs/813"}
]}
EOF
  # Full tests lane: normal cargo test identifier
  cat >"$scenario_dir/log-200-801.txt" <<'EOF'
test pipeline::tests::full_suite_regression ... FAILED
EOF
  cat >"$scenario_dir/log-199-811.txt" <<'EOF'
test pipeline::tests::full_suite_regression ... FAILED
EOF
  # PG lane: a _pg_ test identifier
  cat >"$scenario_dir/log-200-802.txt" <<'EOF'
test server::routes::routes_tests::postgres_force_transition_to_ready_cleans_up_live_state ... FAILED
EOF
  cat >"$scenario_dir/log-199-812.txt" <<'EOF'
test server::routes::routes_tests::postgres_force_transition_to_ready_cleans_up_live_state ... FAILED
EOF
  # High-risk recovery lane: high_risk_recovery:: scenario
  cat >"$scenario_dir/log-200-803.txt" <<'EOF'
test integration_tests::tests::high_risk_recovery::outbox_boundary::scenario_160_1_outbox_batch_delivers_exactly_once ... FAILED
EOF
  cat >"$scenario_dir/log-199-813.txt" <<'EOF'
test integration_tests::tests::high_risk_recovery::outbox_boundary::scenario_160_1_outbox_batch_delivers_exactly_once ... FAILED
EOF
  echo '[]' >"$scenario_dir/open-issues.json"

  # Capture every `gh issue create` invocation (there must be 3 distinct ones).
  cat >"$scenario_dir/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
scenario_dir="$(cd "$(dirname "$0")" && pwd)"
printf '%s\n' "$*" >>"$scenario_dir/gh.log"
cmd="${1-}"; sub="${2-}"
if [[ "$cmd" == "label" && "$sub" == "create" ]]; then exit 0; fi
if [[ "$cmd" == "api" ]]; then
  endpoint="${2-}"
  if [[ "$endpoint" == "/repos/test/repo/actions/workflows/1/runs?branch=main&status=completed&per_page=5" ]]; then
    cat "$scenario_dir/workflow-runs.json"; exit 0
  fi
  if [[ "$endpoint" == "/repos/test/repo/actions/runs/200/jobs?per_page=100" ]]; then
    cat "$scenario_dir/current-jobs.json"; exit 0
  fi
  if [[ "$endpoint" == "/repos/test/repo/actions/runs/199/jobs?per_page=100" ]]; then
    cat "$scenario_dir/previous-jobs.json"; exit 0
  fi
fi
if [[ "$cmd" == "run" && "$sub" == "view" ]]; then
  run_id="${3-}"; job_id=""; prev=""
  for arg in "$@"; do
    if [[ "$prev" == "--job" ]]; then job_id="$arg"; break; fi
    prev="$arg"
  done
  cat "$scenario_dir/log-${run_id}-${job_id}.txt"; exit 0
fi
if [[ "$cmd" == "issue" && "$sub" == "list" ]]; then cat "$scenario_dir/open-issues.json"; exit 0; fi
if [[ "$cmd" == "issue" && "$sub" == "create" ]]; then
  # Capture title + body so downstream assertions can inspect repro.
  title_flag=0; body_flag=0; title=""; body=""
  for arg in "$@"; do
    if [[ "$title_flag" == "1" ]]; then title="$arg"; title_flag=0; continue; fi
    if [[ "$body_flag" == "1" ]]; then body="$arg"; body_flag=0; continue; fi
    if [[ "$arg" == "--title" ]]; then title_flag=1; fi
    if [[ "$arg" == "--body" ]]; then body_flag=1; fi
  done
  printf '=== CREATE ===\ntitle=%s\nbody<<END\n%s\nEND\n' "$title" "$body" >>"$scenario_dir/issue-create.log"
  exit 0
fi
if [[ "$cmd" == "issue" && "$sub" == "comment" ]]; then
  printf '%s\n' "$*" >>"$scenario_dir/issue-comment.txt"; exit 0
fi
if [[ "$cmd" == "issue" && "$sub" == "close" ]]; then
  printf '%s\n' "$*" >>"$scenario_dir/issue-close.txt"; exit 0
fi
echo "unexpected gh args: $*" >&2
exit 1
EOF
  chmod +x "$scenario_dir/gh"

  run_triage_fixture "$scenario_dir"

  # 3 distinct issues created — one per gate identifier
  local create_count
  create_count="$(grep -c '^=== CREATE ===$' "$scenario_dir/issue-create.log" || true)"
  if [[ "$create_count" != "3" ]]; then
    echo "assertion failed: expected 3 ci-red issues for 3 gate failures, got $create_count" >&2
    cat "$scenario_dir/issue-create.log" >&2
    exit 1
  fi

  assert_contains "pipeline::tests::full_suite_regression" "$scenario_dir/issue-create.log"
  assert_contains "postgres_force_transition_to_ready_cleans_up_live_state" "$scenario_dir/issue-create.log"
  assert_contains "scenario_160_1_outbox_batch_delivers_exactly_once" "$scenario_dir/issue-create.log"

  # Distinct repro lines (one per identifier) — verifies owner/repro/followup per gate.
  assert_contains "cargo nextest run --workspace --lib -E 'test(=pipeline::tests::full_suite_regression)' --no-capture" "$scenario_dir/issue-create.log"
  assert_contains "cargo nextest run --workspace --lib -E 'test(=server::routes::routes_tests::postgres_force_transition_to_ready_cleans_up_live_state)' --no-capture" "$scenario_dir/issue-create.log"
  assert_contains "cargo nextest run --workspace --lib -E 'test(=integration_tests::tests::high_risk_recovery::outbox_boundary::scenario_160_1_outbox_batch_delivers_exactly_once)' --no-capture" "$scenario_dir/issue-create.log"

  local followup_count
  followup_count="$(grep -c -- "--label agent:fixture-ci-agent" "$scenario_dir/gh.log" || true)"
  if [[ "$followup_count" -lt "3" ]]; then
    echo "assertion failed: expected at least 3 agent:fixture-ci-agent label applications, got $followup_count" >&2
    exit 1
  fi
}

scenario_sigterm_job_failure_is_skipped_as_flaky() {
  # #3991 / #4245: A failed job whose log has no `test … FAILED` assertion but
  # shows an infrastructure-level termination (SIGTERM / signal 15 / exit 143 /
  # runner cancellation) is flaky runner pressure. A one-off or two-in-a-row
  # occurrence stays skipped and is NOT promoted to a ci-red issue. Here only two
  # runs of history exist (200 + 199) — below the default SIGTERM_ESCALATION_STREAK
  # of 3 — so the persistent-infra escalation cannot fire and the anti-flake skip
  # stands. The paired scenario_persistent_sigterm_escalates covers the 3-streak
  # promotion; scenario_sigterm_streak_broken_by_non_infra_run_stays_skipped covers
  # a broken streak within a sufficient window.
  local scenario_dir="$TMP_DIR/selftest-sigterm-flaky"
  mkdir -p "$scenario_dir"
  install_mock_gh "$scenario_dir"
  write_event_payload "$scenario_dir/event.json"
  cat >"$scenario_dir/workflow-runs.json" <<'EOF'
{"workflow_runs":[{"id":200,"conclusion":"failure"},{"id":199,"conclusion":"failure"}]}
EOF
  cat >"$scenario_dir/current-jobs.json" <<'EOF'
{"jobs":[{"id":901,"name":"Full tests (ubuntu-latest)","conclusion":"failure","html_url":"https://example.com/jobs/901"}]}
EOF
  cat >"$scenario_dir/previous-jobs.json" <<'EOF'
{"jobs":[{"id":902,"name":"Full tests (ubuntu-latest)","conclusion":"failure","html_url":"https://example.com/jobs/902"}]}
EOF
  cat >"$scenario_dir/log-200-901.txt" <<'EOF'
   Compiling agentdesk v0.1.0 (/home/runner/work/AgentDesk/AgentDesk)
    Building [=======================>   ] 812/845: agentdesk(test)
/home/runner/work/_temp/abc.sh: line 3: 1234 Terminated (signal 15) just check
Error: The process '/usr/bin/just' failed with exit code 143
##[error]The operation was canceled.
EOF
  cat >"$scenario_dir/log-199-902.txt" <<'EOF'
   Compiling agentdesk v0.1.0 (/home/runner/work/AgentDesk/AgentDesk)
    Building [=====================>     ] 790/845: agentdesk(test)
/home/runner/work/_temp/def.sh: line 3: 5678 Terminated (signal 15) just check
Error: The process '/usr/bin/just' failed with exit code 143
##[error]The operation was canceled.
EOF
  echo '[]' >"$scenario_dir/open-issues.json"

  run_triage_fixture "$scenario_dir"

  if [[ -f "$scenario_dir/issue-create.txt" || -f "$scenario_dir/issue-comment.txt" || -f "$scenario_dir/issue-close.txt" ]]; then
    echo "assertion failed: SIGTERM/infra-termination job failure must be skipped as flaky, not promoted to ci-red" >&2
    exit 1
  fi
}

scenario_persistent_sigterm_escalates() {
  # #4245: The SAME job terminating at the infrastructure level (SIGTERM / exit
  # 143 / runner shutdown) across SIGTERM_ESCALATION_STREAK (default 3) consecutive
  # main runs is no longer flake — it is a deterministic infra regression (e.g.
  # OOM) and MUST be promoted to a ci-red issue on the `infra::job::…` track. Runs
  # 200, 199 and 198 all show the identical Full-tests infra termination.
  local scenario_dir="$TMP_DIR/selftest-sigterm-escalate"
  mkdir -p "$scenario_dir"
  install_mock_gh "$scenario_dir"
  write_event_payload "$scenario_dir/event.json"
  cat >"$scenario_dir/workflow-runs.json" <<'EOF'
{"workflow_runs":[{"id":200,"conclusion":"failure"},{"id":199,"conclusion":"failure"},{"id":198,"conclusion":"failure"}]}
EOF
  cat >"$scenario_dir/current-jobs.json" <<'EOF'
{"jobs":[{"id":931,"name":"Full tests (ubuntu-latest)","conclusion":"failure","html_url":"https://example.com/jobs/931"}]}
EOF
  cat >"$scenario_dir/previous-jobs.json" <<'EOF'
{"jobs":[{"id":932,"name":"Full tests (ubuntu-latest)","conclusion":"failure","html_url":"https://example.com/jobs/932"}]}
EOF
  cat >"$scenario_dir/previous2-jobs.json" <<'EOF'
{"jobs":[{"id":933,"name":"Full tests (ubuntu-latest)","conclusion":"failure","html_url":"https://example.com/jobs/933"}]}
EOF
  cat >"$scenario_dir/log-200-931.txt" <<'EOF'
   Compiling agentdesk v0.1.0 (/home/runner/work/AgentDesk/AgentDesk)
    Building [=======================>   ] 812/845: agentdesk(test)
/home/runner/work/_temp/abc.sh: line 3: 1234 Terminated (signal 15) just check
Error: The process '/usr/bin/just' failed with exit code 143
##[error]The operation was canceled.
EOF
  cat >"$scenario_dir/log-199-932.txt" <<'EOF'
   Compiling agentdesk v0.1.0 (/home/runner/work/AgentDesk/AgentDesk)
    Building [=====================>     ] 790/845: agentdesk(test)
/home/runner/work/_temp/def.sh: line 3: 5678 Terminated (signal 15) just check
Error: The process '/usr/bin/just' failed with exit code 143
##[error]The operation was canceled.
EOF
  cat >"$scenario_dir/log-198-933.txt" <<'EOF'
   Compiling agentdesk v0.1.0 (/home/runner/work/AgentDesk/AgentDesk)
    Building [====================>      ] 770/845: agentdesk(test)
/home/runner/work/_temp/ghi.sh: line 3: 9012 Terminated (signal 15) just check
Error: The process '/usr/bin/just' failed with exit code 143
##[error]The operation was canceled.
EOF
  echo '[]' >"$scenario_dir/open-issues.json"

  run_triage_fixture "$scenario_dir"

  assert_contains "--title $MAIN_TITLE" "$scenario_dir/issue-create.txt"
  assert_contains "CI Main ID: infra::job::Full tests (ubuntu-latest)" "$scenario_dir/issue-create.txt"
  assert_contains "--label ci-red" "$scenario_dir/issue-create.txt"
  assert_contains "--label agent:fixture-ci-agent" "$scenario_dir/issue-create.txt"
}

scenario_sigterm_streak_broken_by_non_infra_run_stays_skipped() {
  # #4245 anti-flake boundary: even with a sufficient history window (3 runs), a
  # persistent-SIGTERM escalation must fire ONLY on an unbroken streak. Here runs
  # 200 and 199 are infra terminations, but the oldest run 198 is a real
  # `test … FAILED` (a different failure mode), so the infra streak is only 2
  # consecutive — below the default-3 threshold. No ci-red issue may be created.
  local scenario_dir="$TMP_DIR/selftest-sigterm-streak-broken"
  mkdir -p "$scenario_dir"
  install_mock_gh "$scenario_dir"
  write_event_payload "$scenario_dir/event.json"
  cat >"$scenario_dir/workflow-runs.json" <<'EOF'
{"workflow_runs":[{"id":200,"conclusion":"failure"},{"id":199,"conclusion":"failure"},{"id":198,"conclusion":"failure"}]}
EOF
  cat >"$scenario_dir/current-jobs.json" <<'EOF'
{"jobs":[{"id":941,"name":"Full tests (ubuntu-latest)","conclusion":"failure","html_url":"https://example.com/jobs/941"}]}
EOF
  cat >"$scenario_dir/previous-jobs.json" <<'EOF'
{"jobs":[{"id":942,"name":"Full tests (ubuntu-latest)","conclusion":"failure","html_url":"https://example.com/jobs/942"}]}
EOF
  cat >"$scenario_dir/previous2-jobs.json" <<'EOF'
{"jobs":[{"id":943,"name":"Full tests (ubuntu-latest)","conclusion":"failure","html_url":"https://example.com/jobs/943"}]}
EOF
  cat >"$scenario_dir/log-200-941.txt" <<'EOF'
   Compiling agentdesk v0.1.0 (/home/runner/work/AgentDesk/AgentDesk)
/home/runner/work/_temp/abc.sh: line 3: 1234 Terminated (signal 15) just check
Error: The process '/usr/bin/just' failed with exit code 143
##[error]The operation was canceled.
EOF
  cat >"$scenario_dir/log-199-942.txt" <<'EOF'
   Compiling agentdesk v0.1.0 (/home/runner/work/AgentDesk/AgentDesk)
/home/runner/work/_temp/def.sh: line 3: 5678 Terminated (signal 15) just check
Error: The process '/usr/bin/just' failed with exit code 143
##[error]The operation was canceled.
EOF
  # Oldest run in the window is a genuine test failure, not an infra termination —
  # this breaks the infra streak so no escalation may fire.
  cat >"$scenario_dir/log-198-943.txt" <<'EOF'
running 42 tests
test pipeline::tests::some_unrelated_regression ... FAILED
error: test failed, to rerun pass `-p agentdesk --lib`
EOF
  echo '[]' >"$scenario_dir/open-issues.json"

  run_triage_fixture "$scenario_dir"

  if [[ -f "$scenario_dir/issue-create.txt" || -f "$scenario_dir/issue-comment.txt" || -f "$scenario_dir/issue-close.txt" ]]; then
    echo "assertion failed: a broken infra streak (2 of 3 runs) must stay skipped, not promoted to ci-red" >&2
    exit 1
  fi
}

scenario_no_infra_candidates_skips_older_run_lookback() {
  # #4245 cost guard (codex r1): the older-run infra lookback costs extra API
  # calls, so it must NOT fire on history length alone. Here a full 3-run failure
  # window exists (200/199/198), but current + previous are ordinary real test
  # failures with zero infra-termination candidates — so the triage must promote
  # the real failure normally and must NEVER query run 198's jobs/logs. The mock
  # gh records every invocation in gh.log; additionally previous2-jobs.json is
  # deliberately absent, so a regression that queries run 198 also hard-fails.
  local scenario_dir="$TMP_DIR/selftest-no-infra-lookback"
  mkdir -p "$scenario_dir"
  install_mock_gh "$scenario_dir"
  write_event_payload "$scenario_dir/event.json"
  cat >"$scenario_dir/workflow-runs.json" <<'EOF'
{"workflow_runs":[{"id":200,"conclusion":"failure"},{"id":199,"conclusion":"failure"},{"id":198,"conclusion":"failure"}]}
EOF
  cat >"$scenario_dir/current-jobs.json" <<'EOF'
{"jobs":[{"id":951,"name":"PostgreSQL tests","conclusion":"failure","html_url":"https://example.com/jobs/951"}]}
EOF
  cat >"$scenario_dir/previous-jobs.json" <<'EOF'
{"jobs":[{"id":952,"name":"PostgreSQL tests","conclusion":"failure","html_url":"https://example.com/jobs/952"}]}
EOF
  cat >"$scenario_dir/log-200-951.txt" <<'EOF'
test server::routes::routes_tests::postgres_force_transition_to_ready_cleans_up_live_state ... FAILED
EOF
  cat >"$scenario_dir/log-199-952.txt" <<'EOF'
test server::routes::routes_tests::postgres_force_transition_to_ready_cleans_up_live_state ... FAILED
EOF
  echo '[]' >"$scenario_dir/open-issues.json"

  run_triage_fixture "$scenario_dir"

  # Normal 2-consecutive real-failure promotion is unaffected by the cost guard.
  assert_contains "--title $MAIN_TITLE" "$scenario_dir/issue-create.txt"
  assert_contains "CI Main ID: server::routes::routes_tests::postgres_force_transition_to_ready_cleans_up_live_state" "$scenario_dir/issue-create.txt"

  # The older run (198) must never be queried — neither its jobs listing nor logs.
  if grep -F -q -- "/repos/test/repo/actions/runs/198/jobs" "$scenario_dir/gh.log"; then
    echo "assertion failed: no-infra-candidate run must not query older run 198 jobs (cost guard)" >&2
    exit 1
  fi
  if grep -E -q -- 'run view 198( |$)' "$scenario_dir/gh.log"; then
    echo "assertion failed: no-infra-candidate run must not fetch older run 198 logs (cost guard)" >&2
    exit 1
  fi
}

scenario_sigterm_noise_with_real_test_failure_still_creates_issue() {
  # #3991 regression guard: a real `test … FAILED` assertion must still be
  # promoted to a ci-red issue even when the same job log ALSO contains SIGTERM /
  # exit 143 infrastructure noise. The flaky filter only applies to the
  # job-level fallback (zero test-FAILED matches), never to real failures.
  local scenario_dir="$TMP_DIR/selftest-sigterm-real-fail"
  mkdir -p "$scenario_dir"
  install_mock_gh "$scenario_dir"
  write_event_payload "$scenario_dir/event.json"
  cat >"$scenario_dir/workflow-runs.json" <<'EOF'
{"workflow_runs":[{"id":200,"conclusion":"failure"},{"id":199,"conclusion":"failure"}]}
EOF
  cat >"$scenario_dir/current-jobs.json" <<'EOF'
{"jobs":[{"id":911,"name":"Full tests (ubuntu-latest)","conclusion":"failure","html_url":"https://example.com/jobs/911"}]}
EOF
  cat >"$scenario_dir/previous-jobs.json" <<'EOF'
{"jobs":[{"id":912,"name":"Full tests (ubuntu-latest)","conclusion":"failure","html_url":"https://example.com/jobs/912"}]}
EOF
  cat >"$scenario_dir/log-200-911.txt" <<'EOF'
running 42 tests
test pipeline::tests::sigterm_noise_regression ... FAILED
error: test failed, to rerun pass `-p agentdesk --lib`
Caused by:
  process didn't exit successfully: `.../agentdesk-abc123 --skip _pg` (signal: 15, SIGTERM: termination signal)
Error: The process '/usr/bin/just' failed with exit code 143
EOF
  cat >"$scenario_dir/log-199-912.txt" <<'EOF'
running 42 tests
test pipeline::tests::sigterm_noise_regression ... FAILED
error: test failed, to rerun pass `-p agentdesk --lib`
Caused by:
  process didn't exit successfully: `.../agentdesk-def456 --skip _pg` (signal: 15, SIGTERM: termination signal)
Error: The process '/usr/bin/just' failed with exit code 143
EOF
  echo '[]' >"$scenario_dir/open-issues.json"

  run_triage_fixture "$scenario_dir"

  assert_contains "--title $MAIN_TITLE" "$scenario_dir/issue-create.txt"
  assert_contains "CI Main ID: pipeline::tests::sigterm_noise_regression" "$scenario_dir/issue-create.txt"
}

scenario_compile_error_with_sigterm_noise_still_creates_issue() {
  # #3996 regression guard: a genuine job-level compile regression (`error[E…]` /
  # `error: could not compile`) emits NO `test … FAILED` line, so it takes the
  # job-level fallback path. When SIGTERM / exit-143 infra noise is ALSO present
  # (runner tears down after the hard failure), the flaky filter must NOT skip it.
  # `log_has_real_failure` gates the infra skip: real red is still promoted to a
  # ci-red issue across two consecutive red runs. Before #3996 this was a false
  # negative (silently dropped).
  local scenario_dir="$TMP_DIR/selftest-compile-error-sigterm"
  mkdir -p "$scenario_dir"
  install_mock_gh "$scenario_dir"
  write_event_payload "$scenario_dir/event.json"
  cat >"$scenario_dir/workflow-runs.json" <<'EOF'
{"workflow_runs":[{"id":200,"conclusion":"failure"},{"id":199,"conclusion":"failure"}]}
EOF
  cat >"$scenario_dir/current-jobs.json" <<'EOF'
{"jobs":[{"id":921,"name":"Full tests (ubuntu-latest)","conclusion":"failure","html_url":"https://example.com/jobs/921"}]}
EOF
  cat >"$scenario_dir/previous-jobs.json" <<'EOF'
{"jobs":[{"id":922,"name":"Full tests (ubuntu-latest)","conclusion":"failure","html_url":"https://example.com/jobs/922"}]}
EOF
  cat >"$scenario_dir/log-200-921.txt" <<'EOF'
   Compiling agentdesk v0.1.0 (/home/runner/work/AgentDesk/AgentDesk)
error[E0308]: mismatched types
  --> src/pipeline/mod.rs:42:9
   |
42 |         dispatch(count)
   |         ^^^^^^^^ expected `u64`, found `String`
error: could not compile `agentdesk` (lib) due to 1 previous error
/home/runner/work/_temp/abc.sh: line 3: 1234 Terminated (signal 15) just check
Error: The process '/usr/bin/just' failed with exit code 143
##[error]The operation was canceled.
EOF
  cat >"$scenario_dir/log-199-922.txt" <<'EOF'
   Compiling agentdesk v0.1.0 (/home/runner/work/AgentDesk/AgentDesk)
error[E0308]: mismatched types
  --> src/pipeline/mod.rs:42:9
   |
42 |         dispatch(count)
   |         ^^^^^^^^ expected `u64`, found `String`
error: could not compile `agentdesk` (lib) due to 1 previous error
/home/runner/work/_temp/def.sh: line 3: 5678 Terminated (signal 15) just check
Error: The process '/usr/bin/just' failed with exit code 143
##[error]The operation was canceled.
EOF
  echo '[]' >"$scenario_dir/open-issues.json"

  run_triage_fixture "$scenario_dir"

  assert_contains "--title $MAIN_TITLE" "$scenario_dir/issue-create.txt"
  assert_contains "CI Main ID: job::Full tests (ubuntu-latest)" "$scenario_dir/issue-create.txt"
}

scenario_aggregate_failure() {
  local mode="$1" scenario_dir="$TMP_DIR/selftest-aggregate-$1"
  local runs=2 expected="" upstream="failure" shard_log="signal: 15, SIGTERM; exit code 143"
  local index run_id jobs issue_count=0
  mkdir -p "$scenario_dir"
  install_mock_gh "$scenario_dir"
  write_event_payload "$scenario_dir/event.json"
  case "$mode" in
    infra3) runs=3; expected="infra::job::Library sweep shard 0" ;;
    assertion) shard_log="test sweep::regression ... FAILED"; expected="sweep::regression" ;;
    aggregate-assertion) expected="aggregate::regression" ;;
    alone) upstream="skipped"; expected="job::Full tests (ubuntu-latest)" ;;
    unmarked|source-only) expected="job::Full tests (ubuntu-latest)" ;;
  esac
  jq -n --argjson count "$runs" '{workflow_runs: [range(0; $count) | {id: (200 - .), conclusion: "failure"}]}' >"$scenario_dir/workflow-runs.json"
  for (( index = 0; index < runs; index++ )); do
    run_id=$((200 - index))
    jobs="current-jobs.json"
    (( index == 0 )) || jobs="previous-jobs.json"
    (( index < 2 )) || jobs="previous2-jobs.json"
    jq -n --arg upstream "$upstream" '{jobs: [
      {id: 1, name: "Library sweep shard 0", conclusion: $upstream},
      {id: 2, name: "Full tests (ubuntu-latest)", conclusion: "failure"}]}' >"$scenario_dir/$jobs"
    printf '%s\n' "$shard_log" >"$scenario_dir/log-$run_id-1.txt"
    if [[ "$mode" == "unmarked" ]]; then
      echo 'Process completed with exit code 1' >"$scenario_dir/log-$run_id-2.txt"
    else
      printf 'aggregate-only: upstream=full_non_pg result=%s\nProcess completed with exit code 1\n' "$upstream" >"$scenario_dir/log-$run_id-2.txt"
    fi
    [[ "$mode" != "aggregate-assertion" ]] || echo 'test aggregate::regression ... FAILED' >>"$scenario_dir/log-$run_id-2.txt"
    [[ "$mode" != "source-only" ]] || echo 'echo "aggregate-only: upstream=full_non_pg result=$SWEEP_RESULT"' >"$scenario_dir/log-$run_id-2.txt"
  done
  echo '[]' >"$scenario_dir/open-issues.json"
  run_triage_fixture "$scenario_dir"
  issue_count="$(grep -c '^issue create ' "$scenario_dir/gh.log" || true)"
  if [[ -z "$expected" ]]; then
    [[ "$issue_count" == "0" ]] || { echo "assertion failed: two infra failures plus aggregates must create no issue" >&2; exit 1; }
  else
    [[ "$issue_count" == "1" ]] || { echo "assertion failed: aggregate scenario $mode must create exactly one issue, got $issue_count" >&2; exit 1; }
    assert_contains "--title $MAIN_TITLE" "$scenario_dir/issue-create.txt"
  assert_contains "CI Main ID: $expected" "$scenario_dir/issue-create.txt"
  fi
}

scenario_platform_range_and_late_pass() {
  local dir="$TMP_DIR/platform-case" base head jobs run result observed
  base="$(printf 'a%.0s' {1..40})"; head="$(printf 'b%.0s' {1..40})"
  mkdir -p "$dir/platform"
  install_mock_gh "$dir"; install_mock_curl "$dir"
  write_event_payload "$dir/input.json"
  jq --arg head "$head" '.workflow_run += {name:"CI Platform",event:"workflow_run",display_title:("CI Platform "+$head)}' "$dir/input.json" >"$dir/event.json"
  echo '[]' >"$dir/open-issues.json"
  jobs='{"total_count":1,"jobs":[{"name":"Full tests (windows-latest)","conclusion":"failure","steps":[{"name":"Record Windows command failure","conclusion":"success"}]}]}'
  echo "$jobs" >"$dir/jobs-200.json"
  for run in 199 198; do jq '.jobs[0].conclusion="success"' <<<"$jobs" >"$dir/jobs-$run.json"; done
  jq -n --arg title "CI Platform $base" '{total_count:1,workflow_runs:[{id:198,run_attempt:1,display_title:$title,head_branch:"main",event:"workflow_run",conclusion:"success",head_repository:{full_name:"test/repo"}}]}' >"$dir/history.json"
  jq -n --arg base "$base" '
    def commit($sha; $parents; $message): {sha: $sha, parents: ($parents | map({sha: .})), commit: {message: $message}};
    ("c" * 40) as $merge | ("d" * 40) as $inner | ("e" * 40) as $squash |
    [commit($merge; [$base]; "Merge pull request #17 from test/one\n\nfixes (#99)"),
     commit($inner; [$base]; "inner change (#98)"),
     commit($squash; [$merge]; "squashed change (#18)"),
     commit(""; [$squash, $inner]; "Merge pull request #19 from test/two")] |
    {total_commits: length, commits: .}' >"$dir/compare.json"
  run_triage_fixture "$dir"
  assert_contains "$base...$head" "$dir/body-create.md"
  grep -Fxq -- '- 합쳐진 PR: #17, #18, #19' "$dir/body-create.md"
  jq -n --rawfile body "$dir/body-create.md" '[{number:7,state:"open",title:"배포 후보의 Windows 검사 실패를 해결한다",body:$body}]' >"$dir/open-issues.json"
  jq --arg title "CI Platform $base" '.workflow_run += {id:199,conclusion:"success",display_title:$title}' "$dir/event.json" >"$dir/older.json"
  cp "$dir/older.json" "$dir/event.json"
  run_triage_fixture "$dir"
  [[ ! -e "$dir/issue-close.txt" ]]
  jq --arg title "CI Platform $head" '.workflow_run += {id:201,conclusion:"failure",display_title:$title}' "$dir/older.json" >"$dir/event.json"
  cp "$dir/jobs-200.json" "$dir/jobs-201.json"
  run_triage_fixture "$dir"
  [[ ! -e "$dir/issue-comment.txt" ]]
  assert_contains ':latest:test/repo:201:1' "$dir/body-edit.md"
  jq --arg title "CI Platform $(printf 'f%.0s' {1..40})" '.workflow_run += {id:202,conclusion:"failure",display_title:$title}' "$dir/older.json" >"$dir/event.json"
  jq '.jobs[0] += {conclusion:"skipped",steps:[]}' <<<"$jobs" >"$dir/jobs-202.json"
  run_triage_fixture "$dir"
  assert_contains 'Windows 시험을 시작하지 못했습니다' "$dir/body-comment.md"
  jq --arg head "$(printf '9%.0s' {1..40})" '.workflow_run += {id:203,conclusion:"startup_failure",display_title:"CI Platform",head_sha:$head}' "$dir/older.json" >"$dir/event.json"
  echo '{"total_count":0,"jobs":[]}' >"$dir/jobs-203.json"
  run_triage_fixture "$dir"
  assert_contains ':test/repo:203:1 -->' "$dir/body-comment.md"
  jq --arg title "CI Platform $head" '.workflow_run += {id:202,conclusion:"success",display_title:$title}' "$dir/older.json" >"$dir/event.json"
  run_triage_fixture "$dir"
  [[ ! -e "$dir/issue-close.txt" ]]
  jq '.workflow_run.conclusion="cancelled"' "$dir/older.json" >"$dir/event.json"
  : >"$dir/gh.log"
  run_triage_fixture "$dir"
  [[ ! -s "$dir/gh.log" ]]
  echo '{"workflow_runs":[],"total_count":0}' >"$dir/history.json"
  PATH="$dir:$PATH" GITHUB_REPOSITORY=test/repo python3 "$SCRIPT_DIR/ci/platform_candidate.py" report 200 1 "$head" >"$dir/no-pass.md"
  assert_contains '이전에 Windows 시험을 통과한 main 실행이 없습니다.' "$dir/no-pass.md"
  echo '{}' >"$dir/history.json"
  PATH="$dir:$PATH" GITHUB_REPOSITORY=test/repo python3 "$SCRIPT_DIR/ci/platform_candidate.py" report 200 1 "$head" >"$dir/no-history.md"
  assert_contains '마지막 성공 실행 조회 실패' "$dir/no-history.md"
  jq '.action="requested" | .workflow_run.name="CI Main"' "$dir/input.json" >"$dir/event.json"
  for result in true false; do
    if [[ "$result" == true ]]; then
      echo '{"total_count":1,"jobs":[{"name":"red_tests","status":"completed","conclusion":"skipped"}]}' >"$dir/jobs-200.json"
    else
      echo '{"total_count":1,"jobs":[{"name":"red_tests","status":"in_progress","conclusion":null}]}' >"$dir/jobs-200.json"
    fi
    observed="$(PATH="$dir:$PATH" GH_TOKEN=test-token GITHUB_REPOSITORY=test/repo GITHUB_EVENT_NAME=workflow_run GITHUB_EVENT_PATH="$dir/event.json" python3 "$SCRIPT_DIR/ci/platform_candidate.py" candidate)"
    [[ "$observed" == "$result" ]]
  done
}

run_self_test() {
  export AGENTDESK_CI_TRIAGE_AGENT_ID=fixture-ci-agent
  require_cmd jq
  scenario_platform_range_and_late_pass
  scenario_two_run_failure_creates_issue
  scenario_new_issue_triggers_immediate_sync
  scenario_existing_issue_gets_comment_only
  scenario_existing_issue_triggers_immediate_sync
  scenario_two_run_green_closes_issue
  scenario_recovered_infra_job_closes_issue
  scenario_main_suffix_rename_keeps_failure_streak
  scenario_main_suffix_rename_recovery_closes_issues
  scenario_cancelled_run_does_not_close_issue
  scenario_skipped_lane_does_not_close_issue
  scenario_single_failure_stays_pending
  scenario_three_gate_failures_produce_distinct_identifiers
  scenario_sigterm_job_failure_is_skipped_as_flaky
  scenario_persistent_sigterm_escalates
  scenario_sigterm_streak_broken_by_non_infra_run_stays_skipped
  scenario_no_infra_candidates_skips_older_run_lookback
  scenario_sigterm_noise_with_real_test_failure_still_creates_issue
  scenario_compile_error_with_sigterm_noise_still_creates_issue
  scenario_aggregate_failure infra2
  scenario_aggregate_failure infra3
  scenario_aggregate_failure assertion
  scenario_aggregate_failure aggregate-assertion
  scenario_aggregate_failure alone
  scenario_aggregate_failure unmarked
  scenario_aggregate_failure source-only
  echo "self-test passed"
}

main() {
  case "${1-}" in
    --self-test)
      run_self_test
      ;;
    "")
      run_triage
      ;;
    *)
      usage >&2
      exit 1
      ;;
  esac
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "${1-}"
fi

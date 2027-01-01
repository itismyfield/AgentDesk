#!/usr/bin/env bash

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
  conclusion="$(jq -r '.workflow_run.conclusion' "$event_path")"
  tested_head="$(jq -r '.workflow_run.head_sha' "$event_path")"
  if [[ "$(jq -r '.workflow_run.path' "$event_path")" == .github/workflows/ci-platform.yml ]]; then
    series='CI Platform'
    title="$PLATFORM_TITLE"; old_title="$title"; prefix_name=platform; series_label='배포 후보의 Windows 검사'
    [[ "$conclusion" == startup_failure ]] || tested_head="$(python3 "$SCRIPT_DIR/ci/platform_candidate.py" head)"
  else
    series='CI Nightly'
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

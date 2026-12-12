#!/usr/bin/env bash
set -euo pipefail

fail=0

error() {
  echo "ERROR: $*" >&2
  fail=1
}

python3 scripts/ci/nested_libtest.py check || error "nested libtest declarations must pass validation"
python3 scripts/ci/cargo_test_filters.py || error "main, nightly and Windows warm cargo test commands must not carry a name filter"

readonly REQUIRED_CHECKS_JSON='["CI required"]'
readonly REQUIRED_CHECK_MIRROR_SHA256="57c78a2ea1d5587ff1c74d5d25e2e32d25814198c5ee966e2297845c6230a30d"
read -r WSL_RUST_BUILD_RUNNER <<'EXPR'
${{ fromJSON(vars.ADK_CI_BUILD_RUNNER != 'hosted' && ((github.event_name == 'push' && github.ref == 'refs/heads/main') || github.event_name == 'workflow_dispatch' || (github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == github.repository)) && (vars.ADK_CI_BUILD_RUNNER == 'wsl' && '["self-hosted","linux","x64","adk-wsl-rust"]' || '["self-hosted","linux","x64","adk-wsl-rust","gcp"]') || '["ubuntu-24.04"]') }}
EXPR
readonly WSL_RUST_BUILD_RUNNER
readonly WSL_NON_LIB_TEST_RUNNER="${WSL_RUST_BUILD_RUNNER//adk-wsl-rust/adk-wsl-lint}"
readonly RUNNER_MEMORY_STEPS_JSON='{
  "Start runner memory sampler": {"name":"Start runner memory sampler","continue-on-error":true,"shell":"bash","env":{"BASH_ENV":"/dev/null"},"run":"bash scripts/ci/runner-memory.sh start"},
  "Save runner memory checkpoint": {"name":"Save runner memory checkpoint","continue-on-error":true,"shell":"bash","env":{"BASH_ENV":"/dev/null"},"run":"bash scripts/ci/runner-memory.sh checkpoint"},
  "Upload runner memory checkpoint": {"name":"Upload runner memory checkpoint","continue-on-error":true,"timeout-minutes":2,"uses":"actions/upload-artifact@v4","with":{"name":"runner-memory-${{ github.job }}-${{ strategy.job-index || 0 }}-attempt-${{ github.run_attempt }}-before-build","path":"${{ runner.temp }}/runner-memory-checkpoint","if-no-files-found":"warn","retention-days":7}},
  "Begin runner memory step": {"name":"Begin runner memory step","continue-on-error":true,"shell":"bash","env":{"BASH_ENV":"/dev/null"},"run":"bash scripts/ci/runner-memory.sh begin \"$MEMORY_STEP\""},
  "End runner memory step": {"name":"End runner memory step","if":"always()","continue-on-error":true,"shell":"bash","env":{"BASH_ENV":"/dev/null"},"run":"bash scripts/ci/runner-memory.sh end"},
  "Summarize runner memory": {"name":"Summarize runner memory","if":"always()","continue-on-error":true,"timeout-minutes":1,"shell":"bash","env":{"BASH_ENV":"/dev/null"},"run":"bash scripts/ci/runner-memory.sh finish"},
  "Upload runner memory": {"name":"Upload runner memory","if":"always()","continue-on-error":true,"timeout-minutes":2,"uses":"actions/upload-artifact@v4","with":{"name":"runner-memory-${{ github.job }}-${{ strategy.job-index || 0 }}-attempt-${{ github.run_attempt }}","path":"${{ runner.temp }}/runner-memory","if-no-files-found":"warn","retention-days":7}}
}'

pr_workflow=".github/workflows/ci-pr.yml"
main_workflow=".github/workflows/ci-main.yml"
warm_workflow=".github/workflows/ci-windows-cache-warm.yml"
nightly_workflow=".github/workflows/ci-nightly.yml"
sccache_action=".github/actions/sccache-or-nothing/action.yml"

early_helper_pins=()
verify_helper_hash() {
  early_helper_pins+=("$1" "$2")
}

verify_helper_hash scripts/ci/generated_artifact_steps.rb 870d236cd7867ddb578830cb7e60ce864d3c68ec9a4c89d678cf14c0780e98fb || exit 1
verify_helper_hash scripts/ci/main_script_check_shards.rb 88161472dab38b7624221482b9bcf5dfb6d15b1ad39156a13d76b028a6d6ba84 || exit 1
verify_helper_hash scripts/ci/reuse_pr_sweep.py a0d2eb0efa4496a02b7fa26847293bcc961506ef984c9351df4a4dc27d099f79 || exit 1
verify_helper_hash scripts/ci/pr_nextest_wiring.rb fed22042c3e6977066f06e7c50890f36759f00a62a7314234b85e9910ae1ad91 || exit 1
verify_helper_hash .github/actions/pr-nextest-setup/action.yml 4d3df9c76238d8616a60090f04ce57580cadc60e11fd8d50a885f371245ab740 || exit 1
verify_helper_hash scripts/ci/nextest-pr-worker.sh 7782b3a3a8d3d7dedf68afea6172deb540c4efe260749432dde2cda68c33c197 || exit 1
verify_helper_hash scripts/ci/nextest_archives.py 8db2f228c7a8eaf632753af7c19b6db6e89125c30411c157222d2e2337703010 || exit 1
verify_helper_hash scripts/ci/runner-memory.sh a7ff404bcdfd4c9d035f9ac6eae780d30437ee838646b45d4ed53cf43e9d471c || exit 1
verify_helper_hash scripts/ci/preinstalled_tools_wiring.rb 277aaaa2a32c76dec58a97b9d89f4fa407dce4627d2bb588ed8ca9d01af26538 || exit 1

if ! command -v ruby >/dev/null 2>&1; then
  error "ruby is required to validate workflow hardening structurally"
  exit "$fail"
fi

# Run all structural checks in one Ruby process after verifying every helper pin.
if ! ruby - \
  "$pr_workflow" "$main_workflow" "$warm_workflow" "$nightly_workflow" "$sccache_action" \
  "$RUNNER_MEMORY_STEPS_JSON" "$REQUIRED_CHECKS_JSON" "$REQUIRED_CHECK_MIRROR_SHA256" \
  "$WSL_RUST_BUILD_RUNNER" "$WSL_NON_LIB_TEST_RUNNER" \
  "${early_helper_pins[@]}" <<'RUBY'
require "yaml"
require "json"
require "digest"

pr_workflow = ARGV.shift
main_workflow = ARGV.shift
warm_workflow = ARGV.shift
nightly_workflow = ARGV.shift
sccache_action = ARGV.shift
runner_memory_steps_json = ARGV.shift
required_checks_json = ARGV.shift
required_check_mirror_sha256 = ARGV.shift
wsl_rust_build_runner = ARGV.shift
wsl_non_lib_test_runner = ARGV.shift
early_helper_pins = ARGV.dup

def helper_hash_error(helper, expected)
  return "missing #{helper}" unless File.file?(helper)

  actual = Digest::SHA256.file(helper).hexdigest
  return if actual == expected

  "#{helper} content hash mismatch: expected #{expected}, found #{actual}; review the helper and update this pin"
rescue SystemCallError, IOError
  "cannot hash #{helper}"
end

early_helper_pins.each_slice(2) do |helper, expected|
  message = helper_hash_error(helper, expected)
  next unless message

  warn "ERROR: #{message}"
  exit 1
end

require File.expand_path("scripts/ci/pr_nextest_wiring", Dir.pwd)
require File.expand_path("scripts/ci/generated_artifact_steps", Dir.pwd)

$file_text_cache = {}
$yaml_doc_cache = {}
$psych_root_cache = {}

def cached_read(path)
  $file_text_cache[path] ||= File.read(path)
end

def cached_yaml(path)
  return $yaml_doc_cache[path] if $yaml_doc_cache.key?(path)

  $yaml_doc_cache[path] = YAML.safe_load(cached_read(path), aliases: false, filename: path)
end

def cached_psych_root(path)
  return $psych_root_cache[path] if $psych_root_cache.key?(path)

  $psych_root_cache[path] = Psych.parse(cached_read(path), filename: path).root
end

def validate_runner_memory_wiring(memory_json, pr_path, main_path, nightly_path)
specs = JSON.parse(memory_json)
phases = {"rust_build" => ["Archive, list, compare and plan"], "base_compare" => ["Compare tests with the comparison base"], "pg15_owner_proof" => ["PostgreSQL 15 exact owner proof"], "lint" => ["just lint"], "scripts" => ["Run script checks"], "relay_authority_mutations" => ["Require relay-authority mutations to be killed"]}
targets = {
  pr_path => phases.merge("test_non_lib" => ["Non-lib tests and doctests"]),
  main_path => phases.slice("lint", "scripts").merge("rust_build" => ["Archive, list and plan"], "test_non_lib" => ["Non-lib tests and doctests"]),
  nightly_path => phases.slice("rust_build").merge("relay_authority_mutations_full" => phases.fetch("relay_authority_mutations"))
}
errors = []
targets.each do |path, jobs_with_memory|
  jobs = cached_yaml(path).fetch("jobs", {})
  jobs.each do |job_id, job|
    steps = Array(job.is_a?(Hash) && job["steps"])
    observer_steps = steps.select { |step| step.is_a?(Hash) && specs.key?(step["name"]) }
    labels = jobs_with_memory[job_id]
    if labels.nil?
      errors << "#{path}: job #{job_id} must not contain runner memory observers" unless observer_steps.empty?
      next
    end
    expected = [specs.fetch("Start runner memory sampler")]
    if %w[lint pg15_owner_proof].include?(job_id)
      saved, uploaded = specs.values_at("Save runner memory checkpoint", "Upload runner memory checkpoint")
      expected.concat([saved, uploaded])
      index = steps.index(saved)
      first_build = steps.index { |step| step["name"] == (job_id == "lint" ? "just lint" : "Reuse archived lib test binary") }
      errors << "#{path}: job #{job_id} must upload its checkpoint before the build" unless index && first_build && steps[index + 1] == uploaded && index + 1 < first_build
    end
    labels.each do |label|
      begin_step = specs.fetch("Begin runner memory step").merge("env" => {"BASH_ENV" => "/dev/null", "MEMORY_STEP" => label})
      # A conditional build step keeps its begin marker under the same condition.
      build_if = steps.find { |step| step.is_a?(Hash) && step["name"] == label }&.fetch("if", nil)
      begin_step = begin_step.merge("if" => build_if) if build_if
      expected.concat([begin_step, specs.fetch("End runner memory step")])
      index = steps.index(begin_step)
      span_names = path == pr_path && job_id == "scripts" ? ["Protect writer gate aggregate wiring (#5308)", label, "Production PR cap"] : [label]
      span = index && steps[index + 1, span_names.length]
      unless span && span.map { |step| step["name"] } == span_names && steps[index + span_names.length + 1] == specs.fetch("End runner memory step")
        errors << "#{path}: job #{job_id} runner memory boundaries must surround exactly #{span_names.inspect}"
      end
    end
    expected.concat([specs.fetch("Summarize runner memory"), specs.fetch("Upload runner memory")])
    errors << "#{path}: job #{job_id} must retain exact runner memory observer steps" unless observer_steps == expected
    errors << "#{path}: job #{job_id} must start memory observation immediately after checkout" unless steps[1] == expected.first
    errors << "#{path}: job #{job_id} must summarize and upload memory last" unless steps.last(2) == expected.last(2)
  end
end
errors.each { |message| warn message }
exit(errors.empty? ? 0 : 1)
end

def raw_yaml_node(node)
  case node
  when Psych::Nodes::Mapping
    node.children.each_slice(2).each_with_object({}) do |(key, value), mapped|
      unless key.is_a?(Psych::Nodes::Scalar)
        raise "mapping keys must be scalar"
      end
      mapped[key.value] = raw_yaml_node(value)
    end
  when Psych::Nodes::Sequence
    node.children.map { |item| raw_yaml_node(item) }
  when Psych::Nodes::Scalar
    node.value
  else
    raise "unsupported YAML node: #{node.class}"
  end
end

def raw_job_source(path, key_node)
  lines = File.binread(path).lines
  start_line = key_node.start_line
  end_line = ((start_line + 1)...lines.length).find do |index|
    lines[index].match?(/\A  (?:[A-Za-z0-9_-]+|["'][^"']+["']):[ \t]*(?:#.*)?(?:\r?\n)?\z/)
  end || lines.length
  selected = lines[start_line...end_line]
  selected.pop while selected.last&.match?(/\A(?:[ \t]*|  #.*)(?:\r?\n)?\z/)
  selected.join
end

def string_map(value)
  return {} unless value.is_a?(Hash)

  value.each_with_object({}) do |(key, item), mapped|
    mapped[key.to_s] = item
  end
end

def nested_value(value, *keys)
  keys.reduce(value) do |current, key|
    current.is_a?(Hash) ? current[key] : nil
  end
end

def default_shell_for(runs_on)
  runs_on.to_s.match?(/windows/i) ? "pwsh" : "bash"
end

def shell_candidates(document, job, step)
  {
    "step" => step.key?("shell") ? step["shell"] : nil,
    "job_defaults" => nested_value(job, "defaults", "run", "shell"),
    "workflow_defaults" => nested_value(document, "defaults", "run", "shell"),
    "runner_default" => default_shell_for(job["runs-on"]),
  }
end

def working_directory_candidates(document, job, step)
  {
    "step" => step.key?("working-directory") ? step["working-directory"] : nil,
    "job_defaults" => nested_value(job, "defaults", "run", "working-directory"),
    "workflow_defaults" => nested_value(document, "defaults", "run", "working-directory"),
  }
end

def effective_shell(candidates)
  candidates.fetch("step") || candidates.fetch("job_defaults") ||
    candidates.fetch("workflow_defaults") || candidates.fetch("runner_default")
end

def effective_working_directory(candidates)
  candidates.fetch("step") || candidates.fetch("job_defaults") ||
    candidates.fetch("workflow_defaults")
end

def protected_step_inventory(steps)
  protected_names = [
    "Protect writer gate aggregate wiring (#5308)",
    "Run script checks",
  ]
  protected_indices = protected_names.map do |name|
    steps.each_index.find { |index| steps[index].is_a?(Hash) && steps[index]["name"] == name }
  end
  between = if protected_indices.length == 2 && protected_indices.all?
    first, second = protected_indices
    first < second ? steps[(first + 1)...second].map { |step| canonical_yaml(step) } : nil
  end
  {
    "protected_indices" => protected_indices,
    "steps_between_protected" => between || ["<invalid protected-step order>"],
  }
end

def quoted_outputs(run)
  return [] unless run.is_a?(String)

  run.scan(/["']([^"']*)["']/).flatten
end

def runtime_writes(run, marker)
  return [] unless run.is_a?(String)

  escaped_marker = Regexp.escape(marker)
  redirect = /(?:>>|>)\s*["']?\$(?:\{#{escaped_marker}\}|#{escaped_marker})["']?(?:\s*(?:#.*)?)?\z/
  write_lines = run.lines.select { |line| line.strip.match?(redirect) }
  return [] if write_lines.empty?

  outputs = quoted_outputs(write_lines.join)
  if marker == "GITHUB_ENV"
    outputs = outputs.select { |output| output.match?(/\A[A-Za-z_][A-Za-z0-9_]*=/) }
  else
    outputs = outputs.reject { |output| output.include?("GITHUB_PATH") }
  end
  outputs = ["<unparsed write>"] if outputs.empty?
  outputs.map do |output|
    if marker == "GITHUB_ENV" && output.match?(/\A[A-Za-z_][A-Za-z0-9_]*=/)
      key, value = output.split("=", 2)
      {"key" => key, "value" => value}
    elsif marker == "GITHUB_PATH"
      {"path" => output}
    else
      {"unparsed" => output}
    end
  end
end

def effective_execution(document, job_id, step_index)
  jobs = document.fetch("jobs")
  job = jobs.fetch(job_id)
  steps = Array(job["steps"])
  step = steps.fetch(step_index)
  workflow_env = string_map(document["env"])
  job_env = string_map(job["env"])
  env = workflow_env.merge(job_env)
  env_writes = []
  path_writes = []

  steps[0...step_index].each_with_index do |prior_step, prior_index|
    next unless prior_step.is_a?(Hash)

    runtime_writes(prior_step["run"], "GITHUB_ENV").each do |write|
      env_writes << {"step" => prior_index, "write" => write}
      if write["key"]
        env[write["key"]] = write["value"]
      end
    end
    runtime_writes(prior_step["run"], "GITHUB_PATH").each do |write|
      path_writes << {"step" => prior_index, "write" => write}
    end
  end
  unless path_writes.empty?
    env["PATH"] = path_writes.map { |event| event.dig("write", "path") || "<unparsed>" }.join(":")
  end
  step_env = string_map(step["env"])
  effective_env = env.merge(step_env)
  candidates = shell_candidates(document, job, step)
  working_directory = working_directory_candidates(document, job, step)
  {
    "runs-on" => job["runs-on"],
    "protected_step_inventory" => protected_step_inventory(steps),
    "shell_candidates" => candidates,
    "effective_shell" => effective_shell(candidates),
    "working_directory_candidates" => working_directory,
    "effective_working_directory" => effective_working_directory(working_directory),
    "workflow_env" => workflow_env,
    "job_env" => job_env,
    "step_env" => step_env,
    "runtime_env_writes" => env_writes,
    "runtime_path_writes" => path_writes,
    "effective_env" => effective_env,
  }
end

def execution_contract(snapshot, expected)
  canonical_yaml(snapshot) == canonical_yaml(expected)
end

def validate_pr_debug_envs(path, memory_json, wsl_rust_build_runner)
memory_specs = JSON.parse(memory_json)
gate_sha256 = Digest::SHA256.file("scripts/check-ci-runner-hardening.sh").hexdigest
begin
  document = cached_yaml(path)
  yaml_root = cached_psych_root(path)
  raw_document = raw_yaml_node(yaml_root)
rescue StandardError => error
  warn "#{path}: cannot parse YAML: #{error.message}"
  exit 1
end

jobs = document.is_a?(Hash) ? document["jobs"] : nil
raw_jobs = raw_document.is_a?(Hash) ? raw_document["jobs"] : nil
jobs_node = if yaml_root.is_a?(Psych::Nodes::Mapping)
  yaml_root.children.each_slice(2).find do |key_node, _value_node|
    key_node.is_a?(Psych::Nodes::Scalar) && key_node.value == "jobs"
  end&.last
end
unless jobs.is_a?(Hash)
  warn "#{path}: jobs must be a YAML mapping"
  exit 1
end

job_ids = if jobs_node.is_a?(Psych::Nodes::Mapping)
  jobs_node.children.each_slice(2).each_with_object([]) do |(key_node, _value_node), ids|
    ids << key_node.value if key_node.is_a?(Psych::Nodes::Scalar)
  end
else
  []
end
job_id_counts = job_ids.each_with_object(Hash.new(0)) { |job_id, counts| counts[job_id] += 1 }
duplicate_job_ids = job_id_counts.select { |_job_id, count| count > 1 }.keys
unless duplicate_job_ids.empty?
  warn "#{path}: duplicate job IDs are forbidden: #{duplicate_job_ids.sort.join(', ')}"
  exit 1
end

expected_concurrency = {
  "group" => 'ci-pr-${{ github.repository }}-${{ github.event.pull_request.number || github.ref }}',
  "cancel-in-progress" => true,
}
unless document["concurrency"] == expected_concurrency
  warn "#{path}: top-level concurrency must retain the exact fork-safe cancellation policy"
  exit 1
end

trigger = document[true] || document["on"]
trigger_events = case trigger
when Hash
  trigger.keys.map(&:to_s)
when Array
  trigger.map(&:to_s)
when String
  [trigger]
else
  []
end
unless trigger_events == ["pull_request"]
  warn "#{path}: required PR contexts must be triggered only by pull_request"
  exit 1
end
unless trigger["pull_request"] == {"types" => %w[opened synchronize reopened ready_for_review]}
  warn "#{path}: pull_request must retain the default events plus ready_for_review"
  exit 1
end
require File.expand_path("scripts/ci/generated_artifact_steps", Dir.pwd)
script_check_shard_jobs = {
  "scripts" => "cargo",
  "scripts_guards" => "guards",
  "scripts_census" => "census",
  "scripts_contracts" => "contracts",
  "scripts_contracts2" => "contracts2",
  "scripts_contracts3" => "contracts3",
  "scripts_e2e" => "e2e",
}
script_checks_job = jobs["scripts"]
unless script_checks_job.is_a?(Hash)
  warn "#{path}: Script checks runner job (scripts) must be a YAML mapping"
  exit 1
end
unless script_checks_job["if"] == PrNextestWiring.cache_gate("${{ !github.event.pull_request.draft && !cancelled() }}")
  warn "#{path}: Script checks runner job must use !cancelled() for producer-failure fallback"
  exit 1
end
if script_checks_job["continue-on-error"]
  warn "#{path}: Script checks runner job must not be allowed to continue on error"
  exit 1
end
unless script_checks_job["needs"] == "changes"
  warn "#{path}: Script checks runner job must retain exact needs: changes"
  exit 1
end
# Every job the CI required judge reads, with the exact if that runs it; the judge
# accepts a skip only when the changes outputs say the job was not expected.
built_gate = PrNextestWiring::BUILT_GATE
relay_gate = "${{ !github.event.pull_request.draft && !cancelled() && needs.changes.outputs.rust_tests_skip != 'true' }}"
cross_os_gate = "${{ !github.event.pull_request.draft && needs.changes.outputs.rust_compile == 'true' && needs.changes.outputs.cross_os_rust == 'true' }}"
expected_closure_if = {
  "changes" => "${{ !github.event.pull_request.draft }}", "rust_build" => PrNextestWiring::BUILD_GATE, "base_compare" => built_gate,
  "rust_tests" => PrNextestWiring::SWEEP_GATE, "test_non_lib" => PrNextestWiring::NON_LIB_GATE, "test_evidence" => PrNextestWiring::EVIDENCE_GATE,
  "lint" => "${{ !github.event.pull_request.draft && (needs.changes.outputs.rust_or_policy == 'true' || needs.changes.outputs.relay_contract == 'true') }}",
  "scripts" => "${{ !github.event.pull_request.draft && !cancelled() }}", "scripts_guards" => "${{ !github.event.pull_request.draft && !cancelled() }}", "scripts_census" => "${{ !github.event.pull_request.draft && !cancelled() }}", "scripts_contracts" => "${{ !github.event.pull_request.draft && !cancelled() }}",
  "scripts_contracts2" => "${{ !github.event.pull_request.draft && !cancelled() }}",
  "scripts_contracts3" => "${{ !github.event.pull_request.draft && !cancelled() }}",
  "scripts_e2e" => "${{ !github.event.pull_request.draft && !cancelled() }}",
  "dashboard" => "${{ !github.event.pull_request.draft && needs.changes.outputs.dashboard == 'true' }}", "pg15_owner_proof" => built_gate,
  "relay_authority_mutations" => relay_gate,
  "check_fast_cross_os" => cross_os_gate, "check_fast_cross_os_targets" => cross_os_gate,
  "required_contexts" => "${{ always() }}", "rust_scope" => PrNextestWiring::SCOPE_GATE,
}
%w[lint scripts scripts_guards scripts_census scripts_contracts scripts_contracts2 scripts_contracts3 scripts_e2e dashboard relay_authority_mutations check_fast_cross_os check_fast_cross_os_targets].each do |job_id|
  expected_closure_if[job_id] = PrNextestWiring.cache_gate(expected_closure_if.fetch(job_id))
end
changes_job = jobs.fetch("changes")
cache_steps = Array(changes_job["steps"]).select { |step| step["uses"].to_s.start_with?("actions/checkout") || %w[sweep_policy sweep_cache reused_cap].include?(step["id"]) }
cache_wiring = [changes_job["permissions"], changes_job.fetch("outputs").slice(*%w[sweep_cache rust_tests single_wave sweep_proof]), cache_steps]
unless Digest::SHA256.hexdigest(JSON.generate(canonical_yaml(cache_wiring))) == PrNextestWiring::CACHE_LOOKUP_SHA
  warn "#{path}: changed-paths cache verification must remain exact"
  exit 1
end
closure = []
frontier = ["required_contexts"]
until frontier.empty?
  job_id = frontier.shift
  next if closure.include?(job_id)
  job = jobs[job_id]
  unless job.is_a?(Hash) && expected_closure_if.key?(job_id) && job["if"] == expected_closure_if[job_id] && !job.key?("continue-on-error")
    warn "#{path}: required needs closure job #{job_id.inspect} must exist with its exact if and no continue-on-error"
    exit 1
  end
  needs = job["needs"]
  unless needs.nil? || needs.is_a?(String) || (needs.is_a?(Array) && needs.all? { |dependency| dependency.is_a?(String) })
    warn "#{path}: required needs closure job #{job_id} has unsupported needs shape"
    exit 1
  end
  closure << job_id
  frontier.concat(Array(needs))
end
unless closure.sort == expected_closure_if.keys.sort
  warn "#{path}: required needs closure changed; expected #{expected_closure_if.keys.sort.inspect}, found #{closure.sort.inspect}"
  exit 1
end
judge_sha256 = Digest::SHA256.file("scripts/ci/nextest_required.py").hexdigest
pin_run = <<~SH
       pin() {
         actual="$(sha256sum "$1" | cut -d ' ' -f 1)"
         if [ "$actual" != "$2" ]; then
           echo "::error file=$1::content hash mismatch: expected $2, found $actual; review it and update every pin together"
           exit 1
         fi
       }
       pin scripts/ci/nextest_required.py #{judge_sha256}
       pin scripts/check-ci-runner-hardening.sh #{gate_sha256}
       scripts/check-ci-runner-hardening.sh
       python3 scripts/check_writer_gate_ci_wiring.py
     SH
expected_required_job = {
  "name" => "CI required",
  "needs" => expected_closure_if.keys - %w[required_contexts rust_scope],
  "if" => "${{ always() }}",
  "runs-on" => "ubuntu-24.04",
  "timeout-minutes" => 15,
  "permissions" => {"contents" => "read"},
  "steps" => [
    {"name" => "Reject draft PR", "if" => "github.event.pull_request.draft",
     "env" => {"BASH_ENV" => "/dev/null"}, "shell" => "bash",
     "run" => "echo \"draft PR: CI runs when the PR is marked ready for review\"\nexit 1\n"},
    {"uses" => "actions/checkout@v4"},
    {"name" => "Verify pinned judge and CI structure", "id" => "pins", "continue-on-error" => true,
     "env" => {"BASH_ENV" => "/dev/null"}, "shell" => "bash", "run" => pin_run},
    {"name" => "Mark cancelled run", "id" => "cancellation", "if" => "${{ cancelled() }}",
     "run" => 'echo "cancelled=true" >> "$GITHUB_OUTPUT"'},
    {"name" => "Judge required checks", "if" => "${{ always() }}",
     "env" => {"BASH_ENV" => "/dev/null", "NEEDS_JSON" => "${{ toJSON(needs) }}", "PINS_OUTCOME" => "${{ steps.pins.outcome }}", "RUN_CANCELLED" => "${{ steps.cancellation.outputs.cancelled }}"},
     "run" => "python3 scripts/ci/nextest_ci.py required-gate"},
  ],
}
unless canonical_yaml(jobs["required_contexts"]) == canonical_yaml(expected_required_job)
  warn "#{path}: required_contexts must retain its exact judge, pins and needs; expected #{JSON.generate(canonical_yaml(expected_required_job))}"
  exit 1
end
required_key_node = jobs_node.children.each_slice(2).find { |key_node, _| key_node.is_a?(Psych::Nodes::Scalar) && key_node.value == "required_contexts" }&.first
required_source = required_key_node && raw_job_source(path, required_key_node).gsub(/\b[0-9a-f]{64}\b/, "<sha256>")
required_source_sha256 = required_source && Digest::SHA256.hexdigest(required_source)
unless required_source_sha256 == "9c4c113aff895eac9ba83ff6b8f0e7dd94dd7fb44d4e5637d098fd75f6da5639"
  warn "#{path}: required_contexts source bytes changed (scalar tags/styles and exact step surface are pinned); found #{required_source_sha256 || '<missing>'}"
  exit 1
end
unless jobs.all? { |id, job| id == "required_contexts" || job["if"].to_s.match?(/\A\$\{\{ !github\.event\.pull_request\.draft(?: && | \}\}\z)/) }
  warn "#{path}: every non-judge job must defer draft PRs"
  exit 1
end
script_check_steps = Array(script_checks_job["steps"]).select do |step|
  step.is_a?(Hash) && step["name"] == "Run script checks"
end
unless script_check_steps.length == 1
  warn "#{path}: Script checks runner job must retain exactly one \"Run script checks\" step"
  exit 1
end
script_check_step = script_check_steps.fetch(0)
if script_check_step.key?("if")
  warn "#{path}: Script checks runner job \"Run script checks\" step must not define if"
  exit 1
end
if script_check_step["continue-on-error"]
  warn "#{path}: Script checks runner job \"Run script checks\" step must not continue on error"
  exit 1
end
script_check_commands = if script_check_step["run"].is_a?(String)
  script_check_step["run"].lines.map(&:strip).reject(&:empty?)
else
  []
end
unless script_check_commands == ["./scripts/ci-script-checks.sh"]
  warn "#{path}: Script checks runner job \"Run script checks\" step must run exactly ./scripts/ci-script-checks.sh"
  exit 1
end

# #5308: the external step runs the writer-wiring checker and its unittest.
writer_wiring_steps = Array(script_checks_job["steps"]).select do |step|
  step.is_a?(Hash) && step["name"] == "Protect writer gate aggregate wiring (#5308)"
end
unless writer_wiring_steps.length == 1
  warn "#{path}: Script checks runner job must retain exactly one writer gate aggregate wiring step"
  exit 1
end
writer_wiring_step = writer_wiring_steps.fetch(0)
if writer_wiring_step.key?("if")
  warn "#{path}: writer gate aggregate wiring step must not define if"
  exit 1
end
if writer_wiring_step["continue-on-error"]
  warn "#{path}: writer gate aggregate wiring step must not continue on error"
  exit 1
end
writer_wiring_commands = if writer_wiring_step["run"].is_a?(String)
  writer_wiring_step["run"].lines.map(&:strip).reject(&:empty?)
else
  []
end
expected_writer_wiring_commands = [
  "python3 scripts/check_writer_gate_ci_wiring.py",
  "python3 -m unittest tests.test_writer_gate_ci_wiring",
]
unless writer_wiring_commands == expected_writer_wiring_commands
  warn "#{path}: writer gate aggregate wiring step must retain the exact external protection command list"
  exit 1
end

expected_workflow_env = {
  "CARGO_TERM_COLOR" => "always",
  "RUSTC_WRAPPER" => "sccache",
  "SCCACHE_CACHE_SIZE" => "10G",
  "SCCACHE_GHA_ENABLED" => "true",
  "SCCACHE_IDLE_TIMEOUT" => "0",
  "SCCACHE_GHA_RW_MODE" => "${{ github.event_name == 'pull_request' && 'READ_ONLY' || 'READ_WRITE' }}",
  "POSTGRES_SERVICE_IMAGE" => "${{ vars.AGENTDESK_POSTGRES_SERVICE_IMAGE }}",
}
script_check_step_index = Array(script_checks_job["steps"]).index(script_check_step)
script_check_execution = effective_execution(
  document,
  "scripts",
  script_check_step_index,
)
expected_script_check_execution = {
  "runs-on" => PrNextestWiring::SCRIPTS_RUNNER,
  "protected_step_inventory" => {
    "protected_indices" => [11, 12],
    "steps_between_protected" => [],
  },
  "shell_candidates" => {
    "step" => "bash",
    "job_defaults" => nil,
    "workflow_defaults" => nil,
    "runner_default" => "bash",
  },
  "effective_shell" => "bash",
  "working_directory_candidates" => {
    "step" => nil,
    "job_defaults" => nil,
    "workflow_defaults" => nil,
  },
  "effective_working_directory" => nil,
  "workflow_env" => expected_workflow_env,
  "job_env" => {},
  "step_env" => {
    "BASH_ENV" => "/dev/null",
    "PYTHON" => "python3",
    "GFP_EVENT_NAME" => "${{ github.event_name }}",
    "GFP_REPOSITORY" => "${{ github.repository }}",
    "GFP_HEAD_REPOSITORY" => "${{ github.event.pull_request.head.repo.full_name }}",
    "GFP_CANDIDATE_SHA" => "${{ github.sha }}",
    "GFP_BASE_SHA" => "${{ github.event.pull_request.base.sha }}",
    "GFP_HEAD_SHA" => "${{ github.event.pull_request.head.sha }}",
    "TEST_LANE_BASELINE_REF" => "HEAD^1",
    "SCRIPT_CHECK_SHARD" => "cargo",
    "SCRIPT_CHECK_CHANGES_RESULT" => PrNextestWiring::FULL_SCRIPT_SELECTOR,
    "SCRIPT_CHECK_CHANGED_FILES" => "${{ needs.changes.outputs.script_check_files }}",
    "ADK_LIB_TEST_ARTIFACT" => "${{ runner.temp }}/lib-test-artifact",
    "CARGO_PROFILE_DEV_DEBUG" => "0",
    "CARGO_PROFILE_TEST_DEBUG" => "0",
  },
  "runtime_env_writes" => [],
  "runtime_path_writes" => [],
  "effective_env" => expected_workflow_env.merge(
    "BASH_ENV" => "/dev/null",
    "PYTHON" => "python3",
    "GFP_EVENT_NAME" => "${{ github.event_name }}",
    "GFP_REPOSITORY" => "${{ github.repository }}",
    "GFP_HEAD_REPOSITORY" => "${{ github.event.pull_request.head.repo.full_name }}",
    "GFP_CANDIDATE_SHA" => "${{ github.sha }}",
    "GFP_BASE_SHA" => "${{ github.event.pull_request.base.sha }}",
    "GFP_HEAD_SHA" => "${{ github.event.pull_request.head.sha }}",
    "TEST_LANE_BASELINE_REF" => "HEAD^1",
    "SCRIPT_CHECK_SHARD" => "cargo",
    "SCRIPT_CHECK_CHANGES_RESULT" => PrNextestWiring::FULL_SCRIPT_SELECTOR,
    "SCRIPT_CHECK_CHANGED_FILES" => "${{ needs.changes.outputs.script_check_files }}",
    "ADK_LIB_TEST_ARTIFACT" => "${{ runner.temp }}/lib-test-artifact",
    "CARGO_PROFILE_DEV_DEBUG" => "0",
    "CARGO_PROFILE_TEST_DEBUG" => "0",
  ),
}
unless script_check_execution["protected_step_inventory"] == expected_script_check_execution["protected_step_inventory"]
  warn "#{path}: Script checks protected step inventory changed; expected indices [11, 12] with no interstitial steps, found #{JSON.generate(script_check_execution["protected_step_inventory"])}"
  exit 1
end
unless execution_contract(script_check_execution, expected_script_check_execution)
  expected = JSON.generate(canonical_yaml(expected_script_check_execution))
  found = JSON.generate(canonical_yaml(script_check_execution))
  warn "#{path}: Script checks aggregate effective execution changed; expected #{expected}; found #{found}"
  exit 1
end
expected_cap = {"name" => "Production PR cap", "shell" => "bash", "run" => "bash scripts/pr_cap_check.sh", "env" => {"PR_CAP_CI" => "1", "PR_CAP_MODE" => "${{ vars.PR_CAP_MODE || 'enforce' }}", "BASH_ENV" => "/dev/null"}}
cap_steps = Array(script_checks_job["steps"]).select { |step| step.is_a?(Hash) && step["name"] == "Production PR cap" }
unless cap_steps == [expected_cap] && Array(script_checks_job["steps"]).index(expected_cap) == script_check_step_index + 1
  warn "#{path}: production PR cap must retain its unconditional exact post-aggregate execution"
  exit 1
end
evidence_steps = Array(script_checks_job["steps"]).select { |step| step.is_a?(Hash) && step["name"] == "Upload giant-file progress evidence" }
unless evidence_steps == [{"name" => "Upload giant-file progress evidence", "if" => "always()", "continue-on-error" => true, "timeout-minutes" => 10, "uses" => "actions/upload-artifact@v4", "with" => {"path" => "target/giant-file-progress/evidence.json"}}]
  warn "#{path}: giant-file progress evidence upload must remain exact and unconditional"
  exit 1
end

script_check_shard_jobs.each do |job_id, shard|
  next if job_id == "scripts"

  expected_shard_step_env = expected_script_check_execution["step_env"].reject { |key, _| %w[ADK_LIB_TEST_ARTIFACT CARGO_PROFILE_DEV_DEBUG CARGO_PROFILE_TEST_DEBUG].include?(key) }.merge("SCRIPT_CHECK_SHARD" => shard).merge(GeneratedArtifactSteps.env(shard))
  shard_timeout = %w[contracts contracts2 contracts3].include?(shard) ? "60" : "45"
  expected_raw_shard_job = {
    "name" => "Script checks runner (#{shard})",
    "needs" => "changes",
    "if" => PrNextestWiring.cache_gate("${{ !github.event.pull_request.draft && !cancelled() }}"),
    "runs-on" => PrNextestWiring::SCRIPTS_RUNNER,
    "timeout-minutes" => shard_timeout,
    "steps" => [
      {"uses" => "actions/checkout@v4", "with" => {"fetch-depth" => "0"}},
      {"name" => "Setup Python for script checks", "uses" => "actions/setup-python@v5", "with" => {"python-version" => "3.11"}},
      {"name" => "Install script-test Python deps", "run" => "python3 -m pip install --disable-pip-version-check pyyaml"},
      {"name" => "Install shellcheck", "run" => "if ! command -v shellcheck >/dev/null || ! command -v zsh >/dev/null; then (sudo apt-get update || sudo apt-get update) && sudo apt-get install -y shellcheck zsh; fi"},
      {"name" => "Run script checks", "shell" => "bash", "run" => "./scripts/ci-script-checks.sh", "env" => expected_shard_step_env},
    ] + GeneratedArtifactSteps.tail(shard, "pr", raw: true),
  }
  unless raw_jobs.is_a?(Hash) && raw_jobs[job_id] == expected_raw_shard_job
    warn "#{path}: Script checks shard job #{job_id} must retain the exact fixed job surface (raw YAML scalars; checkout/setup/install/run inventory, action refs, timeout-minutes #{shard_timeout}, !cancelled(), no permissions/env/defaults/continue-on-error)"
    exit 1
  end
  run_index = expected_raw_shard_job["steps"].index { |step| step["name"] == "Run script checks" }
  shard_execution = effective_execution(document, job_id, run_index)
  shard_execution.delete("protected_step_inventory")
  expected_shard_execution = expected_script_check_execution.reject { |key, _| key == "protected_step_inventory" }
  expected_shard_execution = expected_shard_execution.merge(
    "step_env" => expected_shard_step_env,
    "effective_env" => expected_shard_execution["effective_env"].reject { |key, _| %w[ADK_LIB_TEST_ARTIFACT CARGO_PROFILE_DEV_DEBUG CARGO_PROFILE_TEST_DEBUG].include?(key) }.merge(expected_shard_step_env),
  )
  unless canonical_yaml(shard_execution) == canonical_yaml(expected_shard_execution)
    expected = JSON.generate(canonical_yaml(expected_shard_execution))
    found = JSON.generate(canonical_yaml(shard_execution))
    warn "#{path}: Script checks shard #{job_id} effective execution changed; expected #{expected}; found #{found}"
    exit 1
  end
end

writer_wiring_step_index = Array(script_checks_job["steps"]).index(writer_wiring_step)
writer_wiring_execution = effective_execution(
  document,
  "scripts",
  writer_wiring_step_index,
)
expected_writer_wiring_execution = {
  "runs-on" => PrNextestWiring::SCRIPTS_RUNNER,
  "protected_step_inventory" => {
    "protected_indices" => [11, 12],
    "steps_between_protected" => [],
  },
  "shell_candidates" => {
    "step" => "bash",
    "job_defaults" => nil,
    "workflow_defaults" => nil,
    "runner_default" => "bash",
  },
  "effective_shell" => "bash",
  "working_directory_candidates" => {
    "step" => nil,
    "job_defaults" => nil,
    "workflow_defaults" => nil,
  },
  "effective_working_directory" => nil,
  "workflow_env" => expected_workflow_env,
  "job_env" => {},
  "step_env" => {},
  "runtime_env_writes" => [],
  "runtime_path_writes" => [],
  "effective_env" => expected_workflow_env,
}
unless writer_wiring_execution["protected_step_inventory"] == expected_writer_wiring_execution["protected_step_inventory"]
  warn "#{path}: Script checks protected step inventory changed; expected indices [11, 12] with no interstitial steps, found #{JSON.generate(writer_wiring_execution["protected_step_inventory"])}"
  exit 1
end
unless execution_contract(writer_wiring_execution, expected_writer_wiring_execution)
  expected = JSON.generate(canonical_yaml(expected_writer_wiring_execution))
  found = JSON.generate(canonical_yaml(writer_wiring_execution))
  warn "#{path}: writer gate aggregate wiring effective execution changed; expected #{expected}; found #{found}"
  exit 1
end

script_steps = Array(script_checks_job["steps"])
script_swap = {"name" => "Ensure swap for the lib test build",
               "if" => "runner.environment == 'github-hosted'", "uses" => "./.github/actions/ensure-swap"}
unless script_steps.select { |step| step.is_a?(Hash) && step["name"] == script_swap["name"] } == [script_swap]
  warn "#{path}: Script checks must retain the hosted-only swap step"
  exit 1
end
setup_specs = {
  "Install Rust toolchain for lib inventory" => {
    "uses" => "dtolnay/rust-toolchain@master",
    "toolchain" => "1.94.1",
  },
  "Setup sccache for lib inventory" => {
    "uses" => "./.github/actions/sccache-or-nothing",
    "enabled" => "${{ runner.environment == 'github-hosted' }}",
  },
  "Cache Cargo dependencies for lib inventory" => {
    "uses" => "Swatinem/rust-cache@v2",
    "cache-targets" => false,
    "cache-bin" => false,
    "shared-key" => "cargo-dependencies-v2",
  },
}
setup_specs.each do |name, spec|
  matches = script_steps.select { |step| step.is_a?(Hash) && step["name"] == name }
  unless matches.length == 1
    warn "#{path}: Script checks must retain exactly one #{name.inspect} step"
    exit 1
  end
  step = matches.fetch(0)
  expected_uses = spec.fetch("uses")
  unless step["uses"] == expected_uses
    warn "#{path}: Script checks #{name.inspect} must use #{expected_uses}"
    exit 1
  end
  if spec.key?("toolchain") && step.dig("with", "toolchain") != spec["toolchain"]
    warn "#{path}: Script checks #{name.inspect} must pin Rust 1.94.1"
    exit 1
  end
  spec.each do |key, expected|
    next if key == "uses" || key == "toolchain"
    unless step.dig("with", key) == expected
      warn "#{path}: Script checks #{name.inspect} must retain #{key}=#{expected.inspect}"
      exit 1
    end
  end
end

# Test results travel only as the plan artifact and per-attempt worker artifacts the audit reads.
expected_uploads = {
  "scripts_contracts" => GeneratedArtifactSteps.uploads("pr"),
  "test_evidence" => [{"name" => "Upload PR scope observation", "if" => "${{ !cancelled() }}", "uses" => "actions/upload-artifact@v4", "with" => {"name" => "nextest-pr-scope-attempt-${{ github.run_attempt }}", "path" => "${{ runner.temp }}/scope-observation.json", "if-no-files-found" => "error", "retention-days" => 14}},
    {"name" => "Upload census execution evidence", "if" => "${{ steps.audit.outputs.census_evidence_dir != '' }}", "continue-on-error" => true, "uses" => "actions/upload-artifact@v4", "with" => {"name" => "legacy-body-census-test-evidence-${{ github.run_attempt }}", "path" => "${{ steps.audit.outputs.census_evidence_dir }}", "if-no-files-found" => "warn", "retention-days" => 7}},
    PrNextestWiring.proof_upload],
  "rust_build" => [{"name" => "Upload nextest plan", "uses" => "actions/upload-artifact@v4", "with" => {"name" => "nextest-plan", "path" => "${{ runner.temp }}/nextest", "if-no-files-found" => "error", "retention-days" => 1, "compression-level" => 0}}],
  "rust_tests" => [{"name" => "Upload worker results", "if" => "always()", "timeout-minutes" => 10, "uses" => "actions/upload-artifact@v4", "with" => {"name" => "nextest-worker-${{ matrix.worker }}-attempt-${{ github.run_attempt }}", "path" => "${{ runner.temp }}/nextest-result", "if-no-files-found" => "warn", "retention-days" => 7}}],
  "rust_scope" => [{"name" => "Upload worker results", "if" => "always()", "timeout-minutes" => 10, "uses" => "actions/upload-artifact@v4", "with" => {"name" => "nextest-worker-${{ matrix.worker }}-attempt-${{ github.run_attempt }}", "path" => "${{ runner.temp }}/nextest-result", "if-no-files-found" => "warn", "retention-days" => 7}}],
}
jobs.each do |job_id, job|
  uploads = Array(job["steps"]).select { |step| step.is_a?(Hash) && step["uses"].to_s.start_with?("actions/upload-artifact") }
  uploads = uploads.reject { |step| (%w[rust_build base_compare pg15_owner_proof lint scripts relay_authority_mutations test_non_lib].include?(job_id) && step == memory_specs.fetch("Upload runner memory")) || (%w[pg15_owner_proof lint].include?(job_id) && step == memory_specs.fetch("Upload runner memory checkpoint")) }
  next if job_id == "scripts" || (uploads.empty? && !expected_uploads.key?(job_id))
  unless uploads == expected_uploads[job_id]
    warn "#{path}: artifact uploads must stay in approved jobs with their exact names"
    exit 1
  end
end

targets = PrNextestWiring.targets(wsl_rust_build_runner).merge({
  "check_fast_cross_os" => {
    "label" => "cross-OS job",
    "name" => 'Fast check + non-PG tests (${{ matrix.os }})',
    "needs" => "changes",
    "if" => PrNextestWiring.cache_gate(cross_os_gate),
    "runs_on" => '${{ matrix.os }}',
    "job_sha256" => "1a9430c37b83ee55b411d841144670bdf1699ace19ac19a3d53500dbaf911e92",
    "cargo_steps" => {
      "cargo check" => {
        "commands" => ["cargo check --workspace --all-targets"],
        "timeout_minutes" => nil,
      },
    },
  },
  "check_fast_cross_os_targets" => {
    "label" => "cross-OS exact targets job",
    "name" => 'Windows exact targets (${{ matrix.os }})',
    "needs" => "changes",
    "if" => PrNextestWiring.cache_gate(cross_os_gate),
    "runs_on" => '${{ matrix.os }}',
    "job_sha256" => "1f6dc098af3f9055d890d23476d97dd1e5baeaed295dda3efdbab845ee398caa",
    "cargo_steps" => {
      "Writer namespace exact Windows targets" => {
        "commands" => ["./scripts/ci/run-writer-namespace-windows-targets.sh"],
        "timeout_minutes" => 60,
        "if_condition" => "runner.os == 'Windows'",
      },
      "Compare Windows Rust test sources with the nextest list" => {
        "commands" => [
          "set -euo pipefail",
          "cargo nextest list --lib --workspace --ignore-default-filter --message-format json > target/universe-windows.json",
          "python scripts/ci/rust_test_sources.py compare --platform windows --list target/universe-windows.json --json-out target/compare-windows.json",
        ],
        "timeout_minutes" => 30,
        "if_condition" => "runner.os == 'Windows'",
        "env" => {"BASH_ENV" => "/dev/null"},
      },
    },
  },
  "pg15_owner_proof" => {
    "label" => "PostgreSQL 15 owner proof job",
    "name" => "PostgreSQL 15 owner proof",
    "needs" => %w[changes rust_build],
    "if" => built_gate,
    "runs_on" => "ubuntu-24.04",
    "job_timeout_minutes" => 50,
    "job_sha256" => "8585e9be7c2e4cde92b32d88fab36d98d21b51339cab448166a6ebaaac7fbba2",
    "cargo_steps" => {
      "Reuse archived lib test binary" => {
        "commands" => ['python3 scripts/ci/lib-test-artifact.py prepare-nextest --source "$RUNNER_TEMP/nextest" --directory "$RUNNER_TEMP/lib-test-artifact"'],
        "timeout_minutes" => 5, "env" => {"BASH_ENV" => "/dev/null"},
      },
      "PostgreSQL 15 exact owner proof" => {
        "commands" => ["python3 scripts/run_test_lane.py --lane pg --max-summaries 4 --expected-ids scripts/ci/pg15_required_ids.txt -- env -u AGENTDESK_ROOT_DIR python3 scripts/ci/lib-test-artifact.py run --require-artifact -- cargo test --lib -- --exact krx_db_tests::run_owner_guard_pg_tests::cancel_rereads_dispatch_claimed_mid_cancel_pg krx_db_tests::run_owner_guard_pg_tests::concurrent_phase_gate_saves_serialize_on_dispatch_row_pg krx_db_tests::run_owner_guard_pg_tests::force_pause_cleanup_waits_for_run_token_pg krx_db_tests::run_owner_guard_pg_tests::legacy_context_only_retry_cannot_escape_cancel_pg krx_db_tests::run_owner_guard_pg_tests::legacy_context_only_retry_waits_on_run_token_not_origin_row_pg krx_db_tests::run_owner_guard_pg_tests::phase_gate_context_create_refused_after_cancel_pg krx_db_tests::run_owner_guard_pg_tests::phase_gate_transfer_foreign_to_target_refused_after_cancel_pg krx_db_tests::run_owner_guard_pg_tests::phase_gate_transfer_target_to_foreign_serializes_with_cancel_pg krx_db_tests::run_owner_guard_pg_tests::rest_revival_refused_for_cancelled_owner_pg krx_db_tests::run_owner_guard_pg_tests::review_recovery_cas_rejects_direct_cancel_pg krx_db_tests::run_owner_guard_pg_tests::review_recovery_refuses_failed_dispatch_of_cancelled_run_pg krx_db_tests::run_owner_guard_pg_tests::review_recovery_waits_for_run_cancel_and_refuses_pg krx_db_tests::run_owner_guard_pg_tests::verdict_rollback_revival_refused_for_cancelled_owner_pg ke_auto_queue_test_host::malformed_context_pg_tests::owner_context_extract_matrix_pg ke_auto_queue_test_host::malformed_context_pg_tests::public_cancel_census_failure_rolls_back_pg ke_auto_queue_test_host::malformed_context_pg_tests::public_cancel_counts_surviving_associated_dispatch_pg ke_auto_queue_test_host::malformed_context_pg_tests::public_cancel_ignores_unrelated_malformed_context_pg ke_auto_queue_test_host::malformed_context_pg_tests::public_end_ignores_unrelated_malformed_context_pg", "python3 scripts/run_test_lane.py --lane pg --max-summaries 4 --expected-ids scripts/ci/pg15_required_engine_ids.txt -- env -u AGENTDESK_ROOT_DIR python3 scripts/ci/lib-test-artifact.py run --require-artifact -- cargo test -p adk-engine --lib -- --exact dispatch::dispatch_cancel::pg_observability_tests::cancel_run_lookup_ignores_malformed_legacy_context", "python3 scripts/run_test_lane.py --lane pg --max-summaries 4 --expected-ids scripts/ci/pg15_required_runtime_ids.txt -- env -u AGENTDESK_ROOT_DIR python3 scripts/ci/lib-test-artifact.py run --require-artifact -- cargo test -p adk-runtime --lib -- --exact db::postgres::tests::postgres_json_extract_0058_up_and_down_preserve_array_path_behavior"],
        "timeout_minutes" => 40,
        "env" => {"ADK_LIB_TEST_ARTIFACT" => "${{ runner.temp }}/lib-test-artifact", "BASH_ENV" => "/dev/null"},
      },
    },
  },
  "relay_authority_mutations" => {
    "label" => "relay-authority mutations job",
    "name" => "Relay authority mutations (${{ matrix.shard }})",
    "needs" => "changes",
    "if" => PrNextestWiring.cache_gate(relay_gate),
    "runs_on" => "ubuntu-24.04",
    "job_sha256" => "cfae1825e8a21621c03b5fde5c054e5b91b924599717bf5149332441c948b656",
    "job_timeout_minutes" => 80,
    "cargo_steps" => {
      "Fetch Cargo dependencies" => {
        "commands" => ["cargo fetch --locked"],
        "timeout_minutes" => 10,
        "if_condition" => "steps.mutation_paths.outputs.mutation_sources != 'false' || steps.mutation_wiring.outputs.wiring_changed != 'false'",
      },
      "Require relay-authority mutations to be killed" => {
        "commands" => ["bash scripts/run_relay_authority_mutations.sh"],
        "timeout_minutes" => 75,
        "if_condition" => "steps.mutation_paths.outputs.mutation_sources != 'false' || steps.mutation_wiring.outputs.wiring_changed != 'false'",
      },
    },
  },
})
keys = %w[CARGO_PROFILE_DEV_DEBUG CARGO_PROFILE_TEST_DEBUG]
protected_step_env = {
  "BASH_ENV" => "/dev/null",
  "CARGO_PROFILE_DEV_DEBUG" => "0",
  "CARGO_PROFILE_TEST_DEBUG" => "0",
}
errors = []
proof_owners = [
  "scripts/ci/run-writer-namespace-windows-targets.sh",
  "scripts/exact_rust_test_proof.py",
]
filter_step = Array(jobs.dig("changes", "steps")).find { |step| step.is_a?(Hash) && step["uses"] == "dorny/paths-filter@v3" }
path_filters = YAML.safe_load(filter_step&.dig("with", "filters").to_s) || {}
proof_owners.product(%w[rust_compile cross_os_rust]).each do |owner, filter|
  errors << "exact Rust proof owner #{owner} must select #{filter} exactly once" unless Array(path_filters[filter]).count(owner) == 1
end

targets.each do |job_id, spec|
  label = spec.fetch("label")
  job = jobs[job_id]
  raw_job = raw_jobs.is_a?(Hash) ? raw_jobs[job_id] : nil
  unless job.is_a?(Hash)
    errors << "#{label} (#{job_id}) must be a YAML mapping"
    next
  end

  canonical_job = canonical_yaml(job)
  job_sha256 = Digest::SHA256.hexdigest(JSON.generate(canonical_job))
  unless job_sha256 == spec.fetch("job_sha256")
    errors << "#{label} semantic structure or command inventory changed; found #{job_sha256}"
  end

  {
    "name" => spec.fetch("name"),
    "needs" => spec.fetch("needs"),
    "if" => spec.fetch("if"),
    "runs-on" => spec.fetch("runs_on"),
  }.each do |field, expected|
    errors << "#{label} must retain exact #{field}" unless job[field] == expected
  end
  if job["continue-on-error"]
    errors << "#{label} must not be allowed to continue on error"
  end
  if spec.key?("job_timeout_minutes") &&
      (!raw_job.is_a?(Hash) || raw_job["timeout-minutes"] != spec["job_timeout_minutes"].to_s)
    errors << "#{label} must retain exact raw timeout-minutes"
  end
  if %w[check_fast_cross_os check_fast_cross_os_targets].include?(job_id)
    strategy = job["strategy"]
    unless strategy.is_a?(Hash)
      errors << "#{label} must retain its matrix strategy"
    else
      errors << "#{label} matrix must fail independently" unless strategy["fail-fast"] == false
      errors << "#{label} must retain the Windows matrix" unless strategy.dig("matrix", "os") == ["windows-latest"]
    end
  end
  if job_id == "rust_build"
    expected_swap = {"name" => "Ensure swap for the lib test build", "uses" => "./.github/actions/ensure-swap",
                     "if" => "runner.environment == 'github-hosted'", "with" => {"size-gb" => "24"}}
    swaps = Array(job["steps"]).select { |step| step["name"] == expected_swap["name"] }
    errors << "PR rust_build must retain the exact swap step" unless swaps == [expected_swap]
  end
  if %w[rust_scope rust_tests].include?(job_id)
    expected_strategy = PrNextestWiring.matrix(job_id)
    errors << "#{label} must use the validated sweep matrix without fail-fast" unless job["strategy"] == expected_strategy
  end

  unless spec["require_debug_env"] == false
    env = job["env"]
    keys.each do |key|
      unless env.is_a?(Hash) && env[key] == "0"
        errors << "#{label} must set job-level #{key} to the string \"0\""
      end
    end
  end

  expected_steps = spec.fetch("cargo_steps")
  raw_steps = raw_job.is_a?(Hash) ? Array(raw_job["steps"]) : []
  seen_steps = []
  Array(job["steps"]).each_with_index do |step, index|
    next unless step.is_a?(Hash)

    name = step["name"]
    run = step["run"]
    step_env = step["env"]
    if expected_steps.key?(name)
      step_spec = expected_steps.fetch(name)
      seen_steps << name
      unless run.is_a?(String)
        errors << "#{label} #{name.inspect} must use a shell run block"
        next
      end
      unless step["shell"] == step_spec.fetch("shell", "bash")
        errors << "#{label} #{name.inspect} must use explicit bash"
      end
      unless step["if"] == step_spec.fetch("if_condition", nil)
        errors << "#{label} #{name.inspect} must retain exact if policy"
      end
      actual_continue_on_error = step["continue-on-error"] || nil
      expected_continue_on_error = step_spec.fetch("continue_on_error", nil) || nil
      unless actual_continue_on_error == expected_continue_on_error
        errors << "#{label} #{name.inspect} must retain exact continue-on-error policy"
      end
      unless step["timeout-minutes"] == step_spec.fetch("timeout_minutes")
        errors << "#{label} #{name.inspect} must retain exact timeout policy"
      end
      raw_step = raw_steps.find { |candidate| candidate.is_a?(Hash) && candidate["name"] == name }
      expected_raw_timeout = step_spec.fetch("timeout_minutes")&.to_s
      unless raw_step.is_a?(Hash) && raw_step["timeout-minutes"] == expected_raw_timeout
        errors << "#{label} #{name.inspect} must retain exact raw timeout policy"
      end
      expected_env = step_spec.fetch("env", protected_step_env)
      unless step_env == expected_env
        errors << "#{label} #{name.inspect} must pin exact step env and disable BASH_ENV"
      end
      lines = run.lines.map(&:strip).reject { |line| line.empty? || line.start_with?("#") }
      unless lines == step_spec.fetch("commands")
        errors << "#{label} #{name.inspect} must retain the exact cargo/test command list"
      end
    elsif !memory_specs.key?(name)
      forbidden = keys + ["BASH_ENV"]
      forbidden.each do |key|
        errors << "#{label} step #{index + 1} must not set #{key}" if step_env.is_a?(Hash) && step_env.key?(key)
        errors << "#{label} step #{index + 1} must not mutate #{key} at runtime" if run.is_a?(String) && run.include?(key)
      end
    end
  end
  expected_steps.each_key do |name|
    errors << "#{label} must retain exactly one #{name.inspect} step" unless seen_steps.count(name) == 1
  end

end

errors.each { |message| warn "#{path}: #{message}" }
exit(errors.empty? ? 0 : 1)
end

def validate_main_lint_and_nextest(main_path, pr_path, nightly_path, memory_json)
memory_specs = JSON.parse(memory_json)
main = cached_yaml(main_path)
main_jobs = main.fetch("jobs", {})
pr_jobs = cached_yaml(pr_path).fetch("jobs", {})
nightly_jobs = cached_yaml(nightly_path).fetch("jobs", {})
errors = []
expected_concurrency = {"group" => 'ci-main-${{ github.ref }}', "cancel-in-progress" => false}
errors << "main must retain its per-ref concurrency with cancel-in-progress disabled" unless main["concurrency"] == expected_concurrency
reuse_shape = Digest::SHA256.hexdigest(JSON.generate(canonical_yaml(main_jobs["reuse_pr_sweep"])))
errors << "main must retain the exact PR sweep verifier and artifact publication" unless reuse_shape == PrNextestWiring::MAIN_REUSE_JOB_SHA
tests_name = "Non-lib tests and doctests"
{"lint" => "Main lint and non-lib tests", "test_non_lib" => "Main non-lib tests"}.each do |job_id, name|
  job = main_jobs[job_id]
  unless job.is_a?(Hash)
    errors << "job #{job_id} is missing"
    next
  end
  errors << "job #{job_id} must be named #{name.inspect}" unless job["name"] == name
  %w[continue-on-error strategy].each { |key| errors << "job #{job_id} must not set #{key}" if job.key?(key) }
  unless job["needs"] == "reuse_pr_sweep" && job["if"] == PrNextestWiring::MAIN_SWEEP_GATE
    errors << "job #{job_id} must run when no PR sweep was reused"
  end
  Array(job["steps"]).each do |step|
    next unless step.is_a?(Hash)
    next if memory_specs.key?(step["name"])
    label = "job #{job_id} step #{(step["name"] || step["uses"] || step["run"]).to_s.inspect}"
    errors << "#{label} must not set continue-on-error" if step.key?("continue-on-error")
    expected_if = if step["name"] == "sccache stats" || step["run"] == "./scripts/ci/postgres-service.sh stop"
      "always()"
    elsif job_id == "test_non_lib"
      case step["name"]
      when "Setup sccache", "Cache Cargo dependencies", "Ensure swap for non-lib tests"
        "runner.environment == 'github-hosted'"
      when "Disable remote compiler cache"
        "runner.environment == 'self-hosted'"
      end
    end
    errors << "#{label} must retain if #{expected_if.inspect}" unless expected_if ? step["if"] == expected_if : !step.key?("if")
  end
end
lint = main_jobs["lint"]
if lint.is_a?(Hash)
  lint_steps = Array(lint["steps"]).select { |step| step.is_a?(Hash) }
  ["Policy JS unit tests", "just fmt-check", "just lint"].each do |name|
    errors << "job lint must have exactly one #{name.inspect} step" unless lint_steps.count { |step| step["name"] == name } == 1
  end
  expected_lint_run = <<~CLIPPY
    set -o pipefail
    mkdir -p target/clippy-observation
    cargo clippy --workspace --all-targets --features adk-base/test-support --message-format=json -- -W clippy::all | tee target/clippy-observation/diagnostics.jsonl
    python3 scripts/check_clippy_warning_count.py --input target/clippy-observation/diagnostics.jsonl --output target/clippy-observation/report.json --baseline scripts/clippy_warning_baseline.json --base-ref HEAD^1
  CLIPPY
  expected_lint = {"name" => "just lint", "shell" => "bash", "run" => expected_lint_run}
  errors << "main Clippy observation must retain exact argv and fail-closed compilation" unless lint_steps.select { |step| step["name"] == "just lint" } == [expected_lint]
  expected_upload = {"name" => "Upload Clippy observation", "uses" => "actions/upload-artifact@v4", "with" => {"name" => "clippy-observation-${{ github.sha }}", "path" => "target/clippy-observation/", "if-no-files-found" => "error"}}
  errors << "main Clippy observation upload must remain exact" unless lint_steps.select { |step| step["name"] == "Upload Clippy observation" } == [expected_upload]
  {"main" => [lint, expected_lint, 2], "PR" => [pr_jobs["lint"], expected_lint.merge("run" => expected_lint_run.sub("--base-ref HEAD^1", '--base-ref "$CLIPPY_BASE_REF"'), "env" => {"CLIPPY_BASE_REF" => "${{ github.event.pull_request.base.sha }}"}), 0]}.each do |label, (job, expected, depth)|
    steps = Array(job && job["steps"])
    errors << "#{label} lint must run on ubuntu-24.04" unless job && job["runs-on"] == "ubuntu-24.04"
    errors << "#{label} lint must cap concurrent Cargo builds at two" unless job && job.dig("env", "CARGO_BUILD_JOBS") == "2"
    errors << "#{label} lint steps must not override the Cargo build cap" if steps.any? { |step| step.fetch("env", {}).key?("CARGO_BUILD_JOBS") }
    errors << "#{label} warning ceiling must retain exact fail-closed execution" unless steps.select { |step| step["name"] == "just lint" } == [expected]
    errors << "#{label} warning baseline comparison requires the base commit checkout" unless steps.first == {"uses" => "actions/checkout@v4", "with" => {"fetch-depth" => depth}}
    toolchain = steps.find { |step| step["name"] == "Install Rust toolchain" }
    errors << "#{label} warning ceiling requires the measured toolchain" unless toolchain && toolchain.dig("with", "toolchain") == "1.94.1"
  end
end
non_lib_run = <<~TESTS
  cargo test --bins --test '*' -- --skip _pg --skip pg_ --skip postgres
  cargo test --doc ClaudeBinary
TESTS
expected_tests = {"name" => tests_name, "shell" => "bash", "env" => {"CARGO_PROFILE_DEV_DEBUG" => "0", "CARGO_PROFILE_TEST_DEBUG" => "0"}, "run" => non_lib_run}
test_steps = Array(main_jobs.dig("test_non_lib", "steps"))
errors << "job test_non_lib must retain the exact non-lib tests and doctests step" unless test_steps.select { |step| step.is_a?(Hash) && step["name"] == tests_name } == [expected_tests]
errors << "job test_non_lib must cap concurrent Cargo builds at two" unless main_jobs.dig("test_non_lib", "env", "CARGO_BUILD_JOBS") == "2"
if main_jobs["test_non_lib"].is_a?(Hash)
  expected_pr = main_jobs["test_non_lib"].merge("name" => "Non-lib tests", "needs" => "changes", "if" => PrNextestWiring::NON_LIB_GATE)
  errors << "PR non-lib tests and doctests must match the main sweep" unless pr_jobs["test_non_lib"] == expected_pr
end
jobs_outside_non_lib = main_jobs.reject { |job_id, _| job_id == "test_non_lib" }.merge("PR lint" => pr_jobs["lint"])
jobs_outside_non_lib.each do |job_id, job|
  next unless job.is_a?(Hash)

  if Array(job["steps"]).any? { |step| step.is_a?(Hash) && (step["name"] == tests_name || step["run"].to_s.match?(/\bcargo test\s+(?:--bins\b|--doc\b)/)) }
    errors << "#{job_id} must keep non-lib tests and doctests in the dedicated job"
  end
end
# Main and Nightly each run a full sweep with their own job layout and retry policy.
built_gate = "${{ !cancelled() && needs.rust_build.result == 'success' }}"
baseline_upload = {"name" => "Upload nextest baseline", "uses" => "actions/upload-artifact@v4", "with" => {"name" => "nextest-baseline", "path" => "${{ runner.temp }}/nextest/plan/plan.json", "if-no-files-found" => "error", "retention-days" => 14}}
role_free = ->(job, role_step) { job.reject { |key, _| %w[needs if].include?(key) }.merge("steps" => Array(job["steps"]).reject { |step| role_step && step.is_a?(Hash) && step["name"] == role_step }) }
{"rust_build" => ["reuse_pr_sweep", PrNextestWiring::MAIN_SWEEP_GATE], "rust_tests" => ["rust_build", built_gate], "test_evidence" => [%w[rust_build rust_tests], built_gate]}.each do |job_id, (needs, gate)|
  main_job, pr_job = main_jobs[job_id], pr_jobs[job_id]
  unless main_job.is_a?(Hash) && pr_job.is_a?(Hash)
    errors << "job #{job_id} must exist in both workflows"
    next
  end
  errors << "main #{job_id} must keep needs #{needs.inspect} and if #{gate.inspect}" unless main_job["needs"] == needs && main_job["if"] == gate
  main_full = role_free.(main_job, "Upload nextest baseline")
  shape = Digest::SHA256.hexdigest(JSON.generate(canonical_yaml(main_full)))
  errors << "main #{job_id} must retain the full sweep job; found #{shape}" unless shape == PrNextestWiring::MAIN_JOB_SHA.fetch(job_id)
  nightly_shape = Digest::SHA256.hexdigest(JSON.generate(canonical_yaml(nightly_jobs[job_id])))
  errors << "nightly #{job_id} must retain the full sweep job; found #{nightly_shape}" unless nightly_shape == PrNextestWiring::NIGHTLY_JOB_SHA.fetch(job_id)
end
main_baseline = Array(main_jobs.dig("rust_build", "steps")).select { |step| step.is_a?(Hash) && step["name"] == "Upload nextest baseline" }
errors << "main rust_build must upload the plan as nextest-baseline for 14 days, exactly once" unless main_baseline == [baseline_upload]
errors << "only rust_build, rust_tests and test_evidence may run the main lib tests" unless main_jobs.none? { |job_id, job| !%w[rust_build rust_tests test_evidence].include?(job_id) && Array(job.is_a?(Hash) && job["steps"]).any? { |step| step.is_a?(Hash) && step["run"].to_s.match?(/cargo nextest|test-postgres|cargo test --lib(?! --no-run)/) } }
lib_run = /cargo nextest|test-postgres|cargo test --lib(?! --no-run)/
errors << "nightly lib tests run only in rust_build, rust_tests, test_evidence and the native nextest-native.sh steps" unless nightly_jobs.none? { |job_id, job| !%w[rust_build rust_tests test_evidence].include?(job_id) && Array(job.is_a?(Hash) && job["steps"]).any? { |step| step.is_a?(Hash) && step["run"].to_s.match?(lib_run) } }
errors.each { |message| warn "#{main_path}: #{message}" }
exit(errors.empty? ? 0 : 1)
end

def validate_windows_cache_warm(warm_path, pr_path, ci_main_path)
warm = cached_yaml(warm_path)
pr = cached_yaml(pr_path)
errors = []
label = "#{warm_path} job windows_cache_warm"
job = warm.fetch("jobs", {})["windows_cache_warm"]
unless job.is_a?(Hash)
  warn "#{label} is missing; PR Windows jobs would compile cold"
  exit 1
end
# Dependency or toolchain changes on main, plus a daily run inside the 7-day cache eviction window.
trigger = (warm[true] || warm["on"]).then { |value| value.is_a?(Hash) ? value : {} }
push = trigger["push"].is_a?(Hash) ? trigger["push"] : {}
warm_paths = ["Cargo.lock", "Cargo.toml", "crates/adk-discord/Cargo.toml", "crates/adk-engine/Cargo.toml", "rust-toolchain.toml", ".cargo/config.toml", ".cargo/config", warm_path]
errors << "#{warm_path}: triggers must be exactly push, schedule and workflow_dispatch" unless trigger.keys.map(&:to_s).sort == %w[push schedule workflow_dispatch]
errors << "#{warm_path}: push must run on main only, filtered by paths alone" unless push.keys.sort == %w[branches paths] && push["branches"] == ["main"]
errors << "#{warm_path}: push paths must be exactly #{warm_paths.inspect}" unless push["paths"] == warm_paths
errors << "#{warm_path}: must keep exactly one daily schedule (cron \"30 16 * * *\")" unless trigger["schedule"] == [{"cron" => "30 16 * * *"}]
# The PR side is READ_ONLY on purpose, so these are asserted directly rather than compared.
errors << "#{warm_path}: sccache must write the shared GHA cache" unless warm.dig("env", "SCCACHE_GHA_ENABLED") == "true" && warm.dig("env", "SCCACHE_GHA_RW_MODE") == "READ_WRITE"
errors << "#{ci_main_path}: windows_cache_warm moved to #{warm_path}; a second warm would double the Windows minutes" if cached_yaml(ci_main_path).fetch("jobs", {}).key?("windows_cache_warm")

# rust-cache and sccache hash these env prefixes, so both workflows must agree.
hashed = ->(env) { (env || {}).select { |key, _| key.to_s.match?(/\A(CARGO|CC|CFLAGS|CXX|CMAKE|RUST)/) } }
errors << "#{label}: workflow CARGO/RUST env must equal #{pr_path}" unless hashed.(warm["env"]) == hashed.(pr["env"])

setup = ->(steps) do
  Array(steps).take_while { |step| step["uses"].to_s.start_with?("actions/checkout", "actions/setup-python", "dtolnay/", "./.github/actions/sccache-or-nothing", "Swatinem/") || step["if"] == "runner.os == 'macOS'" }
    .reject { |step| step["if"] == "runner.os == 'macOS'" }
    .map { |step| step.reject { |key, _| %w[name if].include?(key) } }
end
compile = ->(steps) { Array(steps).select { |step| step["run"].to_s.include?("cargo") } }
warm_compile = compile.(job["steps"])

pr_compile_steps = {
  "check_fast_cross_os" => "cargo check",
  "check_fast_cross_os_targets" => "Writer namespace exact Windows targets",
}
pr_compile_steps.each do |pr_id, step_name|
  pr_job = pr.fetch("jobs", {})[pr_id]
  unless pr_job.is_a?(Hash)
    errors << "#{pr_path} job #{pr_id} is missing"
    next
  end
  errors << "#{label}: env must equal #{pr_id}" unless job["env"] == pr_job["env"]
  errors << "#{label}: setup steps before the compile must equal #{pr_id}" unless setup.(job["steps"]) == setup.(pr_job["steps"])
  pr_shape = Array(pr_job["steps"]).select { |step| step["name"] == step_name }.map { |step| step.slice("shell", "env") }
  errors << "#{label}: compile step shell/env must equal #{pr_id} #{step_name.inspect}" unless pr_shape.length == 1 && warm_compile.map { |step| step.slice("shell", "env") }.uniq == pr_shape
end
pr_check = compile.(pr.dig("jobs", "check_fast_cross_os", "steps")).map { |step| step["run"].strip }
errors << "#{label}: cargo check must equal check_fast_cross_os" unless warm_compile.first&.fetch("run", "")&.strip == pr_check.first

expected_cache = {
  "cache-targets" => false,
  "cache-bin" => false,
  "shared-key" => "cargo-dependencies-v2",
  "save-if" => "${{ github.ref == 'refs/heads/main' }}",
}
cache_steps = Array(job["steps"]).select { |step| step["uses"] == "Swatinem/rust-cache@v2" }
errors << "#{label}: rust-cache must save the shared key from main only" unless cache_steps.map { |step| step["with"] } == [expected_cache]
commands = warm_compile.map { |step| step["run"].strip }
errors << "#{label}: must build exactly check + lib test binary without running tests" unless commands == ["cargo check --workspace --all-targets", "cargo test --workspace --lib --no-run"]
errors << "#{label}: must not gate or depend on other jobs" if job.key?("needs") || job.key?("if")
errors << "#{label}: must stay advisory (continue-on-error: true)" unless job["continue-on-error"] == true
errors << "#{label}: must run on windows-latest" unless job["runs-on"] == "windows-latest"

errors.each { |message| warn message }
exit(errors.empty? ? 0 : 1)
end

# During a GitHub release outage, sccache falls back to an uncached build and PR ripgrep
# falls back to the OS package manager. Both fallbacks emit a warning annotation.
def validate_tool_download_fallbacks(pr_path, main_path, action_path)
errors = []
sccache_uses = "mozilla-actions/sccache-action@v0.0.10"
local_action = "./.github/actions/sccache-or-nothing"
warning = /^echo "::warning[ :]/

begin
  action = YAML.safe_load(File.read(action_path), aliases: false, filename: action_path)
rescue StandardError => error
  action = nil
  errors << "#{action_path}: cannot read the sccache fallback action: #{error.message}"
end
if action
  runs = action.is_a?(Hash) ? action["runs"] : nil
  steps = runs.is_a?(Hash) ? Array(runs["steps"]) : []
  setup, fallback = steps
  errors << "#{action_path}: sccache must be enabled by default" unless action.is_a?(Hash) && action.dig("inputs", "enabled", "default") == "true"
  errors << "#{action_path}: must be a composite action of exactly the setup and fallback steps" unless runs.is_a?(Hash) && runs["using"] == "composite" && steps.length == 2
  unless setup == {"name" => "Setup sccache", "id" => "sccache", "if" => "inputs.enabled == 'true'", "continue-on-error" => true, "uses" => sccache_uses}
    errors << "#{action_path}: first step must be #{sccache_uses} with id sccache and continue-on-error: true"
  end
  run = fallback.is_a?(Hash) ? fallback["run"].to_s : ""
  cleared = run.scan(/^\s*echo "([A-Za-z_][A-Za-z0-9_]*=[^"]*)"/).flatten.sort
  fallback_ok = fallback.is_a?(Hash) && (fallback.keys - %w[name if shell env run]).empty? &&
    fallback["if"] == "inputs.enabled != 'true' || steps.sccache.outcome != 'success'" && fallback["shell"] == "bash" &&
    (fallback["env"] || {}).keys.all? { |key| key == "SCCACHE_SETUP_OUTCOME" }
  errors << "#{action_path}: fallback step must run when sccache is disabled or setup fails, in bash, without continue-on-error or other env" unless fallback_ok
  errors << "#{action_path}: fallback must leave a warning annotation" unless run.lines.any? { |line| line.strip.match?(warning) }
  # Only these line shapes may appear, so no other command can write GITHUB_ENV or GITHUB_PATH.
  run_lines = run.lines.map(&:strip).reject(&:empty?)
  shapes_ok = !run.include?("$(") && !run.include?("`") && run_lines.all? { |line|
    line.match?(/\Aecho "::warning[^">]*"\z/) || line == "{" || line == '} >> "$GITHUB_ENV"' || line.match?(/\Aecho "[A-Za-z_][A-Za-z0-9_]*="\z/)
  }
  unless shapes_ok && cleared == ["RUSTC_WRAPPER=", "SCCACHE_GHA_ENABLED="] && run_lines.include?('} >> "$GITHUB_ENV"')
    errors << "#{action_path}: fallback must clear exactly RUSTC_WRAPPER and SCCACHE_GHA_ENABLED through GITHUB_ENV"
  end
end

workflow_jobs = [pr_path, main_path].to_h { |path| [path, cached_yaml(path).fetch("jobs", {})] }
workflow_jobs.each do |path, jobs|
  jobs.each do |job_id, job|
    Array(job.is_a?(Hash) ? job["steps"] : nil).each do |step|
      next unless step.is_a?(Hash)

      uses = step["uses"].to_s
      label = "#{path} job #{job_id} step #{(step["name"] || uses).inspect}"
      errors << "#{label} must install sccache through #{local_action}" if uses.downcase.start_with?("mozilla-actions/sccache-action")
      errors << "#{label} must not set continue-on-error; the action owns the fallback" if uses == local_action && step.key?("continue-on-error")
    end
  end
end

main_cache_steps = {
  "lint" => {"name" => "Setup sccache"},
  "test_non_lib" => {"name" => "Setup sccache", "if" => "runner.environment == 'github-hosted'"},
  "scripts" => {"name" => "Setup sccache for lib inventory"},
}
main_cache_steps.each do |job_id, expected|
  steps = Array(workflow_jobs.dig(main_path, job_id, "steps"))
  matches = steps.select { |step| step.is_a?(Hash) && (step["name"] == expected["name"] || step["uses"] == local_action) }
  errors << "#{main_path} job #{job_id} must retain exactly one #{expected['name'].inspect} step using #{local_action}" unless matches == [expected.merge("uses" => local_action)]
end

workflow_jobs.fetch(pr_path).each do |job_id, job|
  steps = Array(job.is_a?(Hash) ? job["steps"] : nil)
  steps.each_with_index do |step, index|
    next unless step.is_a?(Hash)

    uses = step["uses"].to_s
    label = "#{pr_path} job #{job_id} step #{(step["name"] || uses).inspect}"
    next unless uses.downcase.start_with?("taiki-e/install-action") && step.dig("with", "tool").to_s.split(",").any? { |tool| tool.strip.match?(/\Aripgrep(@|\z)/) }

    id = step["id"].to_s
    errors << "#{label} must set an id and continue-on-error: true so its fallback can run" unless !id.empty? && step["continue-on-error"] == true
    fallback = steps[index + 1]
    fallback_run = fallback.is_a?(Hash) ? fallback["run"].to_s : ""
    unless fallback.is_a?(Hash) && fallback["if"] == "steps.#{id}.outcome != 'success'" && !fallback.key?("continue-on-error") &&
        fallback_run.include?("apt-get install") && fallback_run.lines.any? { |line| line.strip.match?(warning) }
      errors << "#{label} must be followed by a warning package-manager fallback gated on steps.#{id}.outcome"
    end
    required = steps[(index + 1)..].select { |later| later.is_a?(Hash) && later["run"].to_s.strip == "rg --version" }
    unless required.any? { |later| !later.key?("if") && !later.key?("continue-on-error") }
      errors << "#{label} must be followed by an unconditional rg --version step that fails the job when both installs fail"
    end
  end
end

errors.each { |message| warn message }
exit(errors.empty? ? 0 : 1)
end

# Keep this explicit: deriving approval from workflow values would admit custom runners.
HOSTED_RUNNER_LABELS = %w[ubuntu-24.04 ubuntu-22.04 macos-15 macos-latest windows-latest].freeze

def retired_runner_reference?(value, implicit_expression = false)
  case value
  when Hash
    value.values.any? { |item| retired_runner_reference?(item) }
  when Array
    value.any? { |item| retired_runner_reference?(item) }
  when String
    expressions = value.scan(/\$\{\{((?:'(?:[^']|'')*'|(?!\}\}).)*)\}\}/m).flatten
    expressions << value if implicit_expression && !value.include?("${{")
    expressions.any? do |expression|
      # Quoted expression literals are one token, so documentation is not a variable read.
      tokens = expression.scan(/'(?:[^']|'')*'|[A-Za-z_][A-Za-z0-9_-]*|[^\s]/)
      tokens.each_index.any? do |index|
        next false unless tokens[index].casecmp("vars").zero? && tokens[index - 1] != "."

        property = tokens[index + 1, 2].map(&:downcase)
        property == [".", "macos_runner"] ||
          (property == ["[", "'macos_runner'"] && tokens[index + 3] == "]")
      end
    end
  else
    false
  end
end

def static_matrix_value?(value)
  case value
  when Hash then value.all? { |key, item| static_matrix_value?(key) && static_matrix_value?(item) }
  when Array then value.all? { |item| static_matrix_value?(item) }
  when String then !value.include?("${{")
  else true
  end
end

# Repository policy requires explicit static runner values, including in every include row.
# Exclude cannot approve forbidden candidates; matrix merge semantics are not evaluated.
def matrix_runner_labels(job, axis)
  strategy = job["strategy"]
  matrix = strategy.is_a?(Hash) ? strategy["matrix"] : nil
  return [] unless matrix.is_a?(Hash) && static_matrix_value?(matrix)

  dimensions = matrix.reject { |key, _value| %w[include exclude].include?(key) }
  return [] unless dimensions.all? { |key, values| key.is_a?(String) && values.is_a?(Array) && !values.empty? }
  return [] unless dimensions.key?(axis) || dimensions.empty?

  included = matrix.fetch("include", [])
  excluded = matrix.fetch("exclude", [])
  return [] unless included.is_a?(Array) && excluded.is_a?(Array)
  return [] unless excluded.all? { |row| row.is_a?(Hash) }
  return [] unless included.all? { |row| row.is_a?(Hash) && row.key?(axis) }

  dimensions.fetch(axis, []) + included.map { |row| row[axis] }
end

def hosted_runner?(runner, job)
  case runner
  when String
    return true if HOSTED_RUNNER_LABELS.include?(runner)

    reference = /\A\$\{\{\s*matrix\.([A-Za-z_][A-Za-z0-9_-]*)\s*\}\}\z/.match(runner)
    return false unless reference

    labels = matrix_runner_labels(job, reference[1])
    !labels.empty? && labels.all? { |label| label.is_a?(String) && HOSTED_RUNNER_LABELS.include?(label) }
  when Array
    # Multiple labels require one runner to match all of them, so allow only one selector.
    runner.length == 1 && runner.all? { |label| label.is_a?(String) && hosted_runner?(label, job) }
  when Hash
    labels = runner["labels"]
    runner.keys == ["labels"] && (labels.is_a?(String) || labels.is_a?(Array)) && hosted_runner?(labels, job)
  else
    false
  end
end

def validate_workflow_job_policy(path, main_path, pr_path, wsl_rust_build_runner, wsl_non_lib_test_runner)
begin
  # Workflow aliases are intentionally unsupported. Rejecting them keeps every
  # audited job definition local and explicit instead of expanding YAML graphs.
  document = cached_yaml(path)
rescue StandardError => error
  warn "#{path}: cannot parse YAML: #{error.message}"
  exit 1
end
jobs = document.is_a?(Hash) ? document["jobs"] : nil
unless jobs.is_a?(Hash)
  warn "#{path}: jobs must be a YAML mapping"
  exit 1
end

implicit_retired_reference = jobs.values.any? do |job|
  next false unless job.is_a?(Hash)

  [job, *job.fetch("steps", [])].any? do |entry|
    entry.is_a?(Hash) && retired_runner_reference?(entry["if"], true)
  end
end
if retired_runner_reference?(document) || implicit_retired_reference
  warn "#{path}: hosted runner policy forbids vars.MACOS_RUNNER references"
  exit 1
end
jobs.each do |job_id, job|
  allowed_runner = if path == pr_path && PrNextestWiring::SCRIPT_JOBS.include?(job_id)
    PrNextestWiring::SCRIPTS_RUNNER
  elsif path == pr_path && PrNextestWiring::WORKER_JOBS.include?(job_id)
    PrNextestWiring::WORKER_RUNNER
  elsif job_id == "rust_build" && [main_path, pr_path].include?(path)
    wsl_rust_build_runner
  elsif job_id == "test_non_lib" && [main_path, pr_path].include?(path)
    wsl_non_lib_test_runner
  end
  next if job.is_a?(Hash) && allowed_runner && job["runs-on"] == allowed_runner

  unless job.is_a?(Hash) && !allowed_runner && hosted_runner?(job["runs-on"], job)
    warn "#{path}: jobs.#{job_id}.runs-on violates repository hosted runner policy: use one approved label (scalar or singleton array), optionally under labels, or an explicitly enumerated static matrix runner axis; every include row must specify that axis and exclude cannot approve forbidden candidates; each matrix runner value must be an approved scalar label (#{HOSTED_RUNNER_LABELS.join(', ')})"
    exit 1
  end
end
non_string_job_ids = jobs.keys.reject { |job_id| job_id.is_a?(String) }
unless non_string_job_ids.empty?
  rendered_ids = non_string_job_ids.map(&:inspect).join(", ")
  warn "#{path}: job IDs must be strings; non-string YAML job keys: #{rendered_ids}"
  exit 1
end
ambiguous_plain_job_ids = []
duplicate_job_ids = []
yaml_root = cached_psych_root(path)
if yaml_root.is_a?(Psych::Nodes::Mapping)
  jobs_node = yaml_root.children.each_slice(2).find do |key_node, _value_node|
    key_node.is_a?(Psych::Nodes::Scalar) && key_node.value == "jobs"
  end&.last
  if jobs_node.is_a?(Psych::Nodes::Mapping)
    raw_job_ids = jobs_node.children.each_slice(2).each_with_object([]) do |(key_node, _value_node), ids|
      ids << key_node.value if key_node.is_a?(Psych::Nodes::Scalar)
    end
    job_id_counts = raw_job_ids.each_with_object(Hash.new(0)) { |job_id, counts| counts[job_id] += 1 }
    duplicate_job_ids = job_id_counts.select { |_job_id, count| count > 1 }.keys
    jobs_node.children.each_slice(2) do |key_node, _value_node|
      next unless key_node.is_a?(Psych::Nodes::Scalar) && key_node.respond_to?(:plain)
      next unless key_node.plain &&
        %w[yes no on off true false y n].include?(key_node.value.downcase)

      ambiguous_plain_job_ids << key_node.value
    end
  end
end
unless duplicate_job_ids.empty?
  warn "#{path}: duplicate job IDs are forbidden: #{duplicate_job_ids.sort.join(', ')}"
  exit 1
end
unless ambiguous_plain_job_ids.empty?
  rendered_ids = ambiguous_plain_job_ids.map(&:inspect).join(", ")
  warn "#{path}: ambiguous YAML plain job keys must be quoted or renamed: #{rendered_ids}"
  exit 1
end
end

# One matrix substitution is allowed only when its static prefix/suffix cannot
# render the required check name.
def can_render_context?(name, context)
  return name.strip == context unless name.include?("${{")

  shape_valid = name.scan("${{").length == 1 && name.scan("}}").length == 1
  matrix_name = shape_valid &&
    /\A([^{}]*)\$\{\{\s*matrix\.[A-Za-z_][A-Za-z0-9_.-]*\s*\}\}([^{}]*)\z/.match(name)
  return true unless matrix_name

  [matrix_name[1], matrix_name[2]].any? { |fragment| fragment.include?(context) } ||
    (context.start_with?(matrix_name[1]) && context.end_with?(matrix_name[2]))
end

# Effective check name: an unnamed job publishes its job ID; a matrix job
# without a name expression may add any " (<values>)" suffix (fails closed).
def publishes_context?(job_id, job, context)
  return false unless job.is_a?(Hash)

  name = job["name"].nil? ? job_id.to_s : job["name"].to_s
  return true if can_render_context?(name, context)

  matrix = job["strategy"].is_a?(Hash) ? job["strategy"]["matrix"] : job["strategy"]
  !matrix.nil? && !name.include?("${{") &&
    context.start_with?("#{name.strip} (") && context.end_with?(")")
end

# The branch-protection check name comes only from the required_contexts judge in ci-pr.yml; any other
# job, workflow or checks writer could publish a result the judge never saw.
def validate_required_check_publishers(pr_path, contexts_json, workflow_paths)
contexts = JSON.parse(contexts_json)
errors = []
workflow_paths.each do |path|
  begin
    document = cached_yaml(path)
  rescue StandardError => error
    errors << "#{path}: cannot parse YAML: #{error.message}"
    next
  end
  jobs = document.is_a?(Hash) && document["jobs"].is_a?(Hash) ? document["jobs"] : {}
  # Workflow names do not namespace check names, so any trigger that can
  # report on a candidate SHA (push, dispatch, schedule) counts.
  contexts.each do |context|
    publishers = jobs.select { |job_id, job| publishes_context?(job_id, job, context) }.keys.map(&:to_s)
    expected = path == pr_path ? ["required_contexts"] : []
    next if publishers == expected

    errors << "#{path}: required #{context} check must be published only by #{pr_path} jobs.required_contexts; publishers: #{publishers.inspect}"
  end
  # A check run can carry the required name too, so no job may hold checks: write.
  scopes = {"<workflow>" => document.is_a?(Hash) ? document["permissions"] : nil}
  jobs.each { |job_id, job| scopes[job_id.to_s] = job["permissions"] if job.is_a?(Hash) }
  scopes.each do |scope, permissions|
    next unless permissions == "write-all" || (permissions.is_a?(Hash) && permissions["checks"] == "write")

    errors << "#{path}: #{scope} must not grant checks: write; the required check is a native job"
  end
end

self_path = "scripts/check-ci-runner-hardening.sh"
(Dir.glob(".github/**/*", File::FNM_DOTMATCH) + Dir.glob("scripts/**/*")).sort.each do |file|
  next if !File.file?(file) || file.include?("/__pycache__/") || file == self_path
  next unless File.binread(file).include?("check-runs")

  errors << "#{file}: no CI file may call the check-runs API"
end

errors.each { |message| warn message }
exit(errors.empty? ? 0 : 1)
end

had_error = false
record_error = lambda do |message|
  warn "ERROR: #{message}"
  had_error = true
end
run_check = lambda do |error_message, &block|
  begin
    block.call
  rescue SystemExit => e
    record_error.call(error_message) unless e.status == 0
  rescue StandardError => e
    warn e.full_message
    record_error.call(error_message)
  end
end
run_script = lambda do |script_path, args, error_message|
  run_check.call(error_message) do
    saved = ARGV.dup
    begin
      ARGV.replace(args)
      load File.expand_path(script_path, Dir.pwd)
    ensure
      ARGV.replace(saved)
    end
  end
end

run_script.call(
  "scripts/ci/preinstalled_tools_wiring.rb",
  [pr_workflow, main_workflow],
  "self-hosted install-action steps must sit behind a matching preinstalled-tool check",
)
run_check.call("runner memory observers must retain their exact step shapes, jobs and boundaries") do
  validate_runner_memory_wiring(runner_memory_steps_json, pr_workflow, main_workflow, nightly_workflow)
end
run_script.call(
  "scripts/ci/main_script_check_shards.rb",
  [main_workflow, runner_memory_steps_json],
  "#{main_workflow} must preserve fail-closed giant-file selector and evidence wiring across every script-check shard",
)
run_check.call("#{main_workflow} and #{nightly_workflow} must keep their lint and nextest contracts") do
  validate_main_lint_and_nextest(main_workflow, pr_workflow, nightly_workflow, runner_memory_steps_json)
end
run_check.call("#{warm_workflow} must warm the Windows cargo cache the PR Windows jobs restore") do
  validate_windows_cache_warm(warm_workflow, pr_workflow, main_workflow)
end
run_check.call("#{pr_workflow} and #{main_workflow} must keep building when tool downloads fail") do
  validate_tool_download_fallbacks(pr_workflow, main_workflow, sccache_action)
end

record_error.call("missing #{pr_workflow}") unless File.file?(pr_workflow)

mirror_error = helper_hash_error("scripts/required-check-mirror.sh", required_check_mirror_sha256)
record_error.call(mirror_error) if mirror_error

workflow_directory = ".github/workflows"
if File.symlink?(workflow_directory)
  symlinks = [workflow_directory]
  workflows = []
else
  symlinks = Dir.glob("#{workflow_directory}/**/*", File::FNM_DOTMATCH).select { |path| File.symlink?(path) }.sort
  workflows = Dir.glob("#{workflow_directory}/*.{yml,yaml}", File::FNM_DOTMATCH)
                 .select { |path| File.file?(path) && !File.symlink?(path) }.sort
end

symlinks.each do |workflow|
  record_error.call("#{workflow} must not be a symlink; workflow hardening requires regular files")
end

workflows.each do |workflow|
  content = cached_read(workflow)
  if content.include?("RUSTC_WRAPPER=") && !content.include?("SCCACHE_GHA_ENABLED=")
    record_error.call("#{workflow} clears RUSTC_WRAPPER but not SCCACHE_GHA_ENABLED")
  end
  # ubuntu-latest can roll to an image without Ubuntu apt sources; pin the hosted image.
  record_error.call("#{workflow} must pin hosted Ubuntu to ubuntu-24.04, not ubuntu-latest") if content.include?("ubuntu-latest")
end

workflows.each do |workflow|
  run_check.call("#{workflow} violates hosted runner or job ID policy") do
    validate_workflow_job_policy(workflow, main_workflow, pr_workflow, wsl_rust_build_runner, wsl_non_lib_test_runner)
  end
end
run_check.call("#{pr_workflow} must publish the required check only from the required_contexts judge") do
  validate_required_check_publishers(pr_workflow, required_checks_json, workflows)
end

# Superseded PR heads must release hosted runners immediately. Required
# contexts remain fail-closed on the newest exact SHA; branch protection never
# consumes the cancelled stale SHA's results.
if File.file?(pr_workflow)
  run_check.call("#{pr_workflow} must preserve target-job debug stripping without step overrides") do
    validate_pr_debug_envs(pr_workflow, runner_memory_steps_json, wsl_rust_build_runner)
  end
end

exit(had_error ? 1 : 0)
RUBY
then
  fail=1
fi

exit "$fail"

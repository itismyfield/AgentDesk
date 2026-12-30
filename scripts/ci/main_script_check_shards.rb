require "yaml"
require "json"
require_relative "generated_artifact_steps"
require_relative "pr_nextest_wiring"
path = ARGV.fetch(0)
document = YAML.load_file(path)
jobs = document.fetch("jobs", {})
upload_action = PrNextestWiring.action_pin(jobs, "actions/upload-artifact")
checkout_action = PrNextestWiring.action_pin(jobs, "actions/checkout")
memory_specs = PrNextestWiring.memory_steps(ARGV.fetch(1), upload_action)
errors = []
expected_shards = PrNextestWiring::SCRIPT_JOBS
base_env = {
  "GFP_EVENT_NAME" => "${{ github.event_name }}",
  "GFP_REF" => "${{ github.ref }}",
  "GFP_REF_PROTECTED" => "${{ github.ref_protected }}",
  "GFP_REPOSITORY" => "${{ github.repository }}",
  "GFP_CANDIDATE_SHA" => "${{ github.sha }}",
  "TEST_LANE_BASELINE_REF" => "HEAD^1",
}
selector_key = ->(key) { key.to_s.start_with?("SCRIPT_CHECK_", "GFP_", "TEST_LANE_", "GENERATED_ARTIFACT_") }
errors << "workflow env must not set script-check selector variables" if (document["env"] || {}).keys.any?(&selector_key)
runners = jobs.select do |_, job|
  job.is_a?(Hash) && Array(job["steps"]).any? { |step| step.is_a?(Hash) && step["run"].to_s.include?("ci-script-checks.sh") }
end
errors << "jobs running ci-script-checks.sh must be exactly #{expected_shards.keys.sort}, found #{runners.keys.sort}" unless runners.keys.sort == expected_shards.keys.sort
expected_shards.each do |job_id, shard|
  name = shard == "cargo" ? "Main script checks" : "Main script checks (#{shard})"
  job = jobs[job_id]
  label = "job #{job_id}"
  unless job.is_a?(Hash)
    errors << "#{label} is missing"
    next
  end
  errors << "#{label} must be named #{name.inspect}" unless job["name"] == name
  errors << "#{label} must run on ubuntu-24.04" unless job["runs-on"] == "ubuntu-24.04"
  unless job["if"] == PrNextestWiring::MAIN_SWEEP_GATE && job["needs"] == "reuse_pr_sweep" && !job.key?("continue-on-error")
    errors << "#{label} must run when no PR sweep was reused"
  end
  errors << "#{label} job env must not set script-check selector variables" if (job["env"] || {}).keys.any?(&selector_key)
  steps = Array(job["steps"])
  setup_step = PrNextestWiring.script_setup_step(shard)
  errors << "#{label} must use exact script-checks setup action" unless steps.count(setup_step) == 1
  depth = %w[guards contracts].include?(shard) ? 0 : 2
  errors << "#{label} must check out depth #{depth} first" unless steps.first(2) == PrNextestWiring.checkout_pair(checkout_action, depth)
  runs = steps.select { |step| step.is_a?(Hash) && step["run"].to_s.include?("ci-script-checks.sh") }
  run = runs.first
  unless runs.length == 1 && run["name"] == "Run script checks" && run["run"] == "./scripts/ci-script-checks.sh"
    errors << "#{label} must run ./scripts/ci-script-checks.sh in exactly one Run script checks step"
    next
  end
  %w[if continue-on-error].each { |key| errors << "#{label} Run script checks must not set #{key}" if run.key?(key) }
  debug_env = %w[cargo windows].include?(shard) ? {"CARGO_PROFILE_DEV_DEBUG" => "0", "CARGO_PROFILE_TEST_DEBUG" => "0"} : {}
  expected_env = base_env.merge("SCRIPT_CHECK_SHARD" => shard).merge(debug_env)
  tail = GeneratedArtifactSteps.tail(shard, "main", upload_action)
  if !tail.empty? && steps.drop(steps.index(run) + 1) != tail
    errors << "#{label} must publish the configured artifacts after Run script checks"
  end
  errors << "#{label} Run script checks env must equal #{expected_env}" unless run["env"] == expected_env
end
uploads = jobs.flat_map do |job_id, job|
  next [] unless job.is_a?(Hash)
  Array(job["steps"]).select { |step| step.is_a?(Hash) && step["uses"].to_s.start_with?("actions/upload-artifact") }.map { |step| [job_id, step] }
end
evidence = uploads.select { |_, step| step["name"] == "Upload giant-file progress evidence" }
unless evidence == [["scripts_guards", {"name" => "Upload giant-file progress evidence", "if" => "always()", "timeout-minutes" => 10, "uses" => upload_action, "with" => {"path" => "target/giant-file-progress/evidence.json"}}]]
  errors << "giant-file progress evidence upload must remain exact, unconditional and only in the guards shard job"
end
clippy_upload = {"name" => "Upload Clippy observation", "uses" => upload_action, "with" => {"name" => "clippy-observation-${{ github.sha }}", "path" => "target/clippy-observation/", "if-no-files-found" => "error"}}
generated_uploads = expected_shards.transform_values { |shard| GeneratedArtifactSteps.tail(shard, "main", upload_action) }
generated_uploads["red_tests"] = [{"name" => "Publish RED verdict", "if" => "always() && steps.red.outcome != 'skipped'", "uses" => upload_action,
  "with" => {"name" => "red-result", "path" => "${{ runner.temp }}/red-result.json", "if-no-files-found" => "error", "retention-days" => 1}}]
nextest_upload = ->(job_id, step) { %w[rust_build rust_tests].include?(job_id) && step["uses"] == upload_action && step["with"].to_h["name"].to_s.start_with?("nextest-") }
errors << "artifact uploads must stay in their approved jobs" unless uploads.all? { |job_id, step| job_id == "reuse_pr_sweep" || evidence.include?([job_id, step]) || (job_id == "lint" && step == clippy_upload) || generated_uploads.fetch(job_id, []).include?(step) || nextest_upload.(job_id, step) || (job_id == "test_evidence" && step == PrNextestWiring.proof_upload(upload_action)) || (%w[rust_build lint scripts].include?(job_id) && step == memory_specs.fetch("Upload runner memory")) || (job_id == "lint" && step == memory_specs.fetch("Upload runner memory checkpoint")) }
errors.each { |message| warn "#{path}: #{message}" }
exit(errors.empty? ? 0 : 1)

# Exact PR phase gates and worker wiring. Main and nightly keep their full sweep.
require "json"
require "digest"

module PrNextestWiring
  TRUSTED_PR = "github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == github.repository".freeze
  SCRIPTS_RUNNER = "${{ fromJSON(#{TRUSTED_PR} && vars.ADK_CI_SCRIPTS_RUNNER == 'self-hosted' && '[\"self-hosted\",\"linux\",\"x64\",\"adk-test\"]' || '[\"ubuntu-24.04\"]') }}".freeze
  WORKER_RUNNER = <<~EXPR.split.join(" ").freeze
    ${{ fromJSON(#{TRUSTED_PR} &&
    (matrix.runs_on == 'adk-test' && '["self-hosted","linux","x64","adk-test"]' ||
    matrix.runs_on == 'adk-wsl-test' && '["self-hosted","linux","x64","adk-wsl-test"]') || '["ubuntu-24.04"]') }}
  EXPR
  SCRIPT_JOBS = JSON.parse(IO.popen(["python3", File.join(__dir__, "nextest_required.py")], &:read)).freeze
  WORKER_JOBS = %w[rust_scope rust_tests].freeze

  CACHE_MISS = "needs.changes.outputs.sweep_cache == ''"
  NOT_FULL = "needs.changes.outputs.sweep_cache != 'full'"

  def self.cache_gate(gate, condition = NOT_FULL)
    gate.sub("!github.event.pull_request.draft", "!github.event.pull_request.draft && #{condition}")
  end

  BUILD_GATE = cache_gate("${{ !github.event.pull_request.draft && !cancelled() && needs.changes.outputs.rust_build == 'true' }}")
  TEST_READY = "!github.event.pull_request.draft && !cancelled() && needs.changes.outputs.rust_tests == 'true' && needs.rust_build.result == 'success'"
  BUILT_GATE = cache_gate("${{ #{TEST_READY} }}")
  SCOPE_GATE = cache_gate("${{ #{TEST_READY} && needs.rust_build.outputs.scope_workers != '[]' }}", CACHE_MISS)
  SWEEP_GATE = cache_gate("${{ #{TEST_READY} && (needs.rust_scope.result == 'success' || (needs.rust_scope.result == 'skipped' && needs.rust_build.outputs.scope_workers == '[]')) }}", CACHE_MISS)
  EVIDENCE_GATE = cache_gate("${{ !github.event.pull_request.draft && !cancelled() }}", CACHE_MISS)
  NON_LIB_GATE = cache_gate("${{ !github.event.pull_request.draft && !cancelled() && needs.changes.outputs.rust_tests == 'true' }}", CACHE_MISS)
  MAIN_SWEEP_GATE = "${{ !cancelled() && needs.reuse_pr_sweep.outputs.reused != 'true' }}"
  FULL_SCRIPT_SELECTOR = "${{ needs.changes.outputs.sweep_proof == 'true' && 'full-sweep' || needs.changes.result }}"
  CACHE_LOOKUP_SHA = "a86087bac32385458a17f9e0324172817543a030687c658101e4291154bbee94"
  MAIN_REUSE_JOB_SHA = "73a31cebff32b6bff4283fad68aa0b821774189e0117ac9b5258819ae935a06a"

  ROTATING_ACTIONS = %w[actions/setup-node dorny/paths-filter actions/setup-java actions/upload-artifact actions/setup-python].freeze

  def self.action_pin(jobs, action)
    references = jobs.values.flat_map { |job| job.is_a?(Hash) ? Array(job["steps"]) : [] }
                     .map { |step| step["uses"] if step.is_a?(Hash) }
                     .grep(/\A#{Regexp.escape(action)}(?:@|\z)/).uniq
    unless references.length == 1 && references.first.match?(/\A#{Regexp.escape(action)}@[0-9a-fA-F]{40}\z/)
      raise ArgumentError, "expected one shared commit SHA for #{action}"
    end
    references.first
  end

  def self.memory_steps(json, upload_action)
    JSON.parse(json).each_value do |step|
      step["uses"] = upload_action if step["uses"] == "actions/upload-artifact"
    end
  end

  def self.job_fingerprint(job)
    shape = canonical_yaml(job)
    Array(shape.is_a?(Hash) && shape["steps"]).each do |step|
      next unless step.is_a?(Hash) && step["uses"].is_a?(String)

      action, revision = step["uses"].split("@", 2)
      next unless ROTATING_ACTIONS.include?(action)
      raise ArgumentError, "expected a commit SHA for #{action}" unless revision&.match?(/\A[0-9a-fA-F]{40}\z/)

      step["uses"] = action
    end
    Digest::SHA256.hexdigest(JSON.generate(shape))
  end

  def self.proof_upload(upload_action)
    {
      "name" => "Upload reusable sweep evidence", "id" => "sweep_upload",
      "if" => "steps.sweep_proof.outcome == 'success'", "continue-on-error" => true,
      "timeout-minutes" => 1, "uses" => upload_action,
      "with" => {
        "name" => "nextest-reuse-${{ steps.sweep_proof.outputs.tree }}",
        "path" => "${{ runner.temp }}/nextest/plan/plan.json\n${{ runner.temp }}/nextest-results\n",
        "if-no-files-found" => "error", "retention-days" => 7,
      },
    }
  end

  GCP_BUILD = "${{ runner.environment == 'self-hosted' && vars.ADK_CI_BUILD_RUNNER == 'gcp' }}"
  MAIN_JOB_SHA = {
    "rust_build" => "1e39a859f0945d89c9eb9f476ceb458d04eb887f568f0c9db8df1b5f82f7405d",
    "rust_tests" => "c7bc075bf48824f10332039326a0ef39b66a66ffa2e472983598d830aa1fd9a7",
    "test_evidence" => "0bdfd34d75bccd4c4a2b7fa193eda2a9a99738271e9ca95f9f9894cfbb559c9a",
  }.freeze
  NIGHTLY_JOB_SHA = {
    "rust_build" => "a3c009f29b217b66c195201332d2d1bfb418a420e5a12e913a43df5e8eaade81",
    "rust_tests" => "a6c0a313b52fa5b92491c016895b3713b242d383aa9146a7ce74f195a24dbdba",
    "test_evidence" => "a24573a87919918e6e6a84b7fc6c2224cd0e1d6b5d01ec94de7129060c2c7474",
  }.freeze

  def self.matrix(job_id)
    output = job_id == "rust_scope" ? "scope_workers" : "full_workers"
    {"fail-fast" => false, "matrix" => {"include" => "${{ fromJSON(needs.rust_build.outputs.#{output}) }}"}}
  end

  def self.targets(runner)
    {
      "rust_build" => {
        "label" => "nextest build and plan job", "name" => "Rust tests build and plan",
        "needs" => "changes", "if" => BUILD_GATE, "runs_on" => runner,
        "job_timeout_minutes" => 100, "job_sha256" => "24cec0d93eac3bdc3eaea0dad5e5f4bc5e164d6b46c6ba1e9ec94f78790355e9",
        "cargo_steps" => {
          "Disable remote compiler cache" => {
            "commands" => [%q{printf 'RUSTC_WRAPPER=\nSCCACHE_GHA_ENABLED=\nADK_CARGO_PRIORITY=1\n' >> "$GITHUB_ENV"}], "timeout_minutes" => nil,
            "if_condition" => "runner.environment == 'self-hosted'", "env" => {"BASH_ENV" => "/dev/null"},
          },
          "Check preinstalled cargo-nextest" => {
            "commands" => ['bash scripts/ci/preinstalled-tool.sh "$TOOL"'], "timeout_minutes" => nil,
            "if_condition" => "runner.environment == 'self-hosted'", "env" => {"BASH_ENV" => "/dev/null", "TOOL" => "cargo-nextest@0.9.149"},
          },
          "Archive, list, compare and plan" => {
            "commands" => [
              "set -euo pipefail", 'NEXTEST_DIR="$RUNNER_TEMP/nextest"', 'mkdir -p "$NEXTEST_DIR" "$RUNNER_TEMP/nextest-census"',
              'python3 scripts/ci/nextest_ci.py archive --output "$NEXTEST_DIR" --workspace-remap "$GITHUB_WORKSPACE" \\',
              '--extract-to "$RUNNER_TEMP/nextest-census" --memory-phase "Archive, list, compare and plan"',
              'mapfile -t archives < "$NEXTEST_DIR/archive-args"',
              'python3 scripts/check_relay_authority_contract.py --nextest-list "$NEXTEST_DIR/universe.json"',
              'python3 scripts/ci/rust_test_sources.py compare --platform linux --list "$NEXTEST_DIR/universe.json" \\',
              '--json-out "$NEXTEST_DIR/compare.json"',
              'mapfile -t timings < <(bash scripts/ci/nextest-timings.sh "$RUNNER_TEMP/nextest-timings")',
              'python3 scripts/ci/nextest_ci.py plan --universe "$NEXTEST_DIR/universe.json" \\',
              '"${archives[@]}" --workers 12 --sha "$GITHUB_SHA" --scope linux-lib \\',
              %q{--rust-version 1.94.1 --nextest-version "$(${{ runner.environment == 'self-hosted' && 'ADK_CARGO_SLOT_HELD=1 ' || '' }}cargo nextest --version | awk 'NR==1 {print $2}')" \\},
              "--target x86_64-unknown-linux-gnu --build-option CARGO_PROFILE_DEV_DEBUG=0 \\",
              '--build-option CARGO_PROFILE_TEST_DEBUG=0 --retry-mode all-once --pr-scope "$GITHUB_OUTPUT" --output "$NEXTEST_DIR/plan" "${timings[@]}"',
              'python3 scripts/ci/nextest_ci.py selector-audit --plan "$NEXTEST_DIR/plan/plan.json"',
            ],
            "timeout_minutes" => 45, "env" => {
              "BASH_ENV" => "/dev/null", "GH_TOKEN" => "${{ github.token }}", "PR_HEAD_SHA" => "${{ github.event.pull_request.head.sha }}",
              "PR_FULL_SWEEP" => "${{ needs.changes.outputs.single_wave }}",
              "ADK_CI_PR_WORKERS" => "${{ vars.ADK_CI_PR_WORKERS }}",
              "ADK_CI_WORKER_MODE" => "${{ #{TRUSTED_PR} && (vars.ADK_CI_WORKER_MODE || 'mixed') || 'hosted' }}",
              "ADK_CI_HOSTED_WORKERS" => "${{ vars.ADK_CI_HOSTED_WORKERS }}",
              "ADK_CI_WSL_WORKERS" => "${{ vars.ADK_CI_WSL_WORKERS }}",
            },
          },
        },
      },
      # The workers do not wait for it; the judge still requires it through N.
      "base_compare" => {
        "label" => "nextest base comparison job", "name" => "Rust tests base comparison",
        "needs" => %w[changes rust_build], "if" => BUILT_GATE, "runs_on" => "ubuntu-24.04",
        "job_timeout_minutes" => 60, "job_sha256" => "193912492fefa530ab2aa6d4aa841c88e9663fd727e5c4c6ffa209fbd9107be4",
        "cargo_steps" => {
          # Dropping this step or changing its argv (a report-only diff) is rejected here.
          "Compare tests with the comparison base" => {
            "commands" => ['bash scripts/ci/nextest-base-diff.sh "$RUNNER_TEMP/nextest"'], "timeout_minutes" => 40,
            "env" => {"BASH_ENV" => "/dev/null", "GH_TOKEN" => "${{ github.token }}", "PR_HEAD_SHA" => "${{ github.event.pull_request.head.sha }}"},
          },
        },
      },
      "rust_scope" => {
        "label" => "nextest worker job", "name" => "Rust tests (worker ${{ matrix.worker }})",
        "needs" => %w[changes rust_build], "if" => SCOPE_GATE, "runs_on" => WORKER_RUNNER,
        "job_timeout_minutes" => 75, "job_sha256" => "1c9b8b9f3adbf07982ad35a59068ce58fb50cc04b3e277687a6cc9baa1c511c8", "require_debug_env" => false,
        "cargo_steps" => {
          "Verify archive and plan" => {
            "commands" => ['python3 scripts/ci/nextest_ci.py verify-archive --plan "$RUNNER_TEMP/nextest/plan/plan.json" --worker ${{ matrix.worker }} --archive "$RUNNER_TEMP/nextest/lib-tests.tar.zst" --config "$RUNNER_TEMP/nextest/plan/worker-${{ matrix.worker }}.toml" --sha "$GITHUB_SHA" --record "$RUNNER_TEMP/nextest-result"'],
            "timeout_minutes" => nil, "env" => {"BASH_ENV" => "/dev/null"},
          },
          "Run planned tests" => {
            "commands" => ['bash scripts/ci/nextest-pr-worker.sh ${{ matrix.worker }} scope'],
            "timeout_minutes" => 60, "env" => {"BASH_ENV" => "/dev/null", "ADK_TEST_HERDR_BIN" => "${{ steps.setup.outputs.herdr-bin }}"},
          },
        },
      },
      "rust_tests" => {
        "label" => "nextest worker job", "name" => "Rust tests (worker ${{ matrix.worker }})",
        "needs" => %w[changes rust_build rust_scope], "if" => SWEEP_GATE, "runs_on" => WORKER_RUNNER,
        "job_timeout_minutes" => 75, "job_sha256" => "5323ae9ae42bc900ebbe17c2557554bb2ce7ac1a0aaada3c954eb11f985eb95e", "require_debug_env" => false,
        "cargo_steps" => {
          "Verify archive and plan" => {
            "commands" => ['python3 scripts/ci/nextest_ci.py verify-archive --plan "$RUNNER_TEMP/nextest/plan/plan.json" --worker ${{ matrix.worker }} --archive "$RUNNER_TEMP/nextest/lib-tests.tar.zst" --config "$RUNNER_TEMP/nextest/plan/worker-${{ matrix.worker }}.toml" --sha "$GITHUB_SHA" --record "$RUNNER_TEMP/nextest-result"'],
            "timeout_minutes" => nil, "env" => {"BASH_ENV" => "/dev/null"},
          },
          "Run planned tests" => {
            "commands" => ['bash scripts/ci/nextest-pr-worker.sh ${{ matrix.worker }}'],
            "timeout_minutes" => 60, "env" => {"BASH_ENV" => "/dev/null", "ADK_TEST_HERDR_BIN" => "${{ steps.setup.outputs.herdr-bin }}"},
          },
        },
      },
      "test_evidence" => {
        "label" => "nextest evidence job", "name" => "Rust tests evidence",
        "needs" => %w[changes rust_build rust_scope rust_tests], "if" => EVIDENCE_GATE, "runs_on" => "ubuntu-24.04",
        "job_timeout_minutes" => 15, "job_sha256" => "52cff07ca54463318e1127f8e5f04fa4cb78e0d6a75719cce38d860162edfb58", "require_debug_env" => false,
        "cargo_steps" => {
          "Audit worker results" => {
            "commands" => [
              "set -euo pipefail", 'plan="$RUNNER_TEMP/nextest/plan/plan.json"',
              'python3 scripts/ci/nextest_ci.py collect-results --plan "$plan" --artifacts "$RUNNER_TEMP/nextest-artifacts" \\',
              '--output "$RUNNER_TEMP/nextest-results"',
              'python3 scripts/ci/nextest_ci.py selector-audit --plan "$plan"', "status=0",
              'python3 scripts/ci/nextest_ci.py audit --plan "$plan" --results "$RUNNER_TEMP/nextest-results" \\',
              '--json-out "$RUNNER_TEMP/verdict.json" --summary-out "$RUNNER_TEMP/summary.md" \\',
              '--pr-scope-out "$RUNNER_TEMP/scope-observation.json" --pr-scope-result "$SCOPE_RESULT" \\',
              '--pr-full-result "$FULL_RESULT" || status=$?',
              'cat "$RUNNER_TEMP/summary.md" >> "$GITHUB_STEP_SUMMARY"', 'exit "$status"',
            ],
            "timeout_minutes" => nil, "if_condition" => "${{ !cancelled() && steps.plan.outcome == 'success' }}",
            "env" => {"BASH_ENV" => "/dev/null", "SCOPE_RESULT" => "${{ needs.rust_scope.result }}",
                      "FULL_RESULT" => "${{ needs.rust_tests.result }}"},
          },
          "Record unavailable Rust evidence" => {
            "commands" => [
              '[ ! -f "$RUNNER_TEMP/scope-observation.json" ] || exit 0',
              "reason=rust-build-unavailable",
              'if [ "$RUST_TESTS" = false ] && { [ "$BUILD_RESULT" = success ] || [ "$BUILD_RESULT" = skipped ]; }; then',
              "reason=rust-path-filter", 'elif [ "$BUILD_RESULT" = success ]; then',
              "reason=plan-unavailable", "fi",
              'python3 scripts/ci/nextest_ci.py pr-scope-unavailable --reason "$reason" --output "$RUNNER_TEMP/scope-observation.json"',
            ],
            "timeout_minutes" => nil, "if_condition" => "${{ !cancelled() && steps.audit.outcome != 'success' }}",
            "env" => {"BASH_ENV" => "/dev/null", "RUST_TESTS" => "${{ needs.changes.outputs.rust_tests }}",
                      "BUILD_RESULT" => "${{ needs.rust_build.result }}"},
          },
        },
      },
    }
  end
end

def canonical_yaml(value)
  case value
  when Hash
    value.keys.sort_by(&:to_s).each_with_object({}) do |key, canonical|
      item = value[key]
      next if key.to_s == "continue-on-error" && (item.nil? || item == false)

      canonical[key.to_s] = canonical_yaml(item)
    end
  when Array
    value.map { |item| canonical_yaml(item) }
  else
    value
  end
end

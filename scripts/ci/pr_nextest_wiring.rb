# Exact PR phase gates and worker wiring. Main and nightly keep their full sweep.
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
  CACHE_LOOKUP_SHA = "731f4982ba77ec7102e27b0cb51caa24fc84333a4b6c9534f7d4a388d34d5e8a"
  MAIN_REUSE_JOB_SHA = "728d8ad7d403822671779e10e571ed153f5fce0fc769b6f66ed5c8322f0f2a56"

  def self.proof_upload
    {
      "name" => "Upload reusable sweep evidence", "id" => "sweep_upload",
      "if" => "steps.sweep_proof.outcome == 'success'", "continue-on-error" => true,
      "timeout-minutes" => 1, "uses" => "actions/upload-artifact@v4",
      "with" => {
        "name" => "nextest-reuse-${{ steps.sweep_proof.outputs.tree }}",
        "path" => "${{ runner.temp }}/nextest/plan/plan.json\n${{ runner.temp }}/nextest-results\n",
        "if-no-files-found" => "error", "retention-days" => 7,
      },
    }
  end

  GCP_BUILD = "${{ runner.environment == 'self-hosted' && vars.ADK_CI_BUILD_RUNNER != 'wsl' && vars.ADK_CI_BUILD_RUNNER != 'hosted' }}"
  MAIN_JOB_SHA = {
    "rust_build" => "764c30ccd9bda3612b48194a4c9d7ff3518fcdbf32e5941b51c668b54e5a4043",
    "rust_tests" => "be5533f7c9b5f4a723ca3bdbfdcdeeaa4a4d87ff75105267b8429a202b4a8355",
    "test_evidence" => "e33db54573815b05b6fb731bf1dfe8331bb74f318c062d5bdbd87161d8955c77",
  }.freeze
  NIGHTLY_JOB_SHA = {
    "rust_build" => "14fd415465776392831efe1712e5d5284b1222bc116475d5f38cacc2a4e7f5ff",
    "rust_tests" => "5bc09740aa0144f09a65526fd12b65050ef2fd59356f62be7b9956c5ddcc0758",
    "test_evidence" => "3ff4dd30afd72a399fba01f9c22963d990e2a1ca97d46841786661f1ae911336",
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
        "job_timeout_minutes" => 100, "job_sha256" => "55399fe043e60fe956715cc62619cea4ec3ae184bc1bb3d6aae393cc403912c4",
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
              'source scripts/ci/nextest-timing-prefetch.sh "$RUNNER_TEMP"', 'export NEXTEST_DIR="$RUNNER_TEMP/nextest"', 'mkdir -p "$NEXTEST_DIR" "$RUNNER_TEMP/nextest-census"',
              'nextest_phase archive-list python3 scripts/ci/nextest_ci.py archive --output "$NEXTEST_DIR" --workspace-remap "$GITHUB_WORKSPACE" \\',
              '--extract-to "$RUNNER_TEMP/nextest-census" --memory-phase "Archive, list, compare and plan"',
              'mapfile -t archives < "$NEXTEST_DIR/archive-args"',
              %q{nextest_phase relay "$BASH" -euo pipefail -c '},
              'python3 scripts/check_relay_authority_contract.py --nextest-list "$NEXTEST_DIR/universe.json"', "'",
              %q{nextest_phase source-compare "$BASH" -euo pipefail -c '},
              'python3 scripts/ci/rust_test_sources.py compare --platform linux --list "$NEXTEST_DIR/universe.json" \\',
              '--json-out "$NEXTEST_DIR/compare.json"', "'",
              "nextest_timing_join",
              'nextest_phase plan python3 scripts/ci/nextest_ci.py plan --universe "$NEXTEST_DIR/universe.json" \\',
              '"${archives[@]}" --workers 12 --sha "$GITHUB_SHA" --scope linux-lib \\',
              %q{--rust-version 1.94.1 --nextest-version "$(${{ runner.environment == 'self-hosted' && 'ADK_CARGO_SLOT_HELD=1 ' || '' }}cargo nextest --version | awk 'NR==1 {print $2}')" \\},
              "--target x86_64-unknown-linux-gnu --build-option CARGO_PROFILE_DEV_DEBUG=0 \\",
              '--build-option CARGO_PROFILE_TEST_DEBUG=0 --retry-mode all-once --pr-scope "$GITHUB_OUTPUT" --output "$NEXTEST_DIR/plan" "${timings[@]}"',
              'nextest_phase selector python3 scripts/ci/nextest_ci.py selector-audit --plan "$NEXTEST_DIR/plan/plan.json"',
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
        "job_timeout_minutes" => 60, "job_sha256" => "7fa99d4a509cb9871dfd93f4cc5da644ec1329281356be8cd3178f57ac79c924",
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
        "job_timeout_minutes" => 75, "job_sha256" => "f435213792b0a92fabb625917455ba19ef233c4497c8e2f2d6dca8f7d13e41e6", "require_debug_env" => false,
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
        "job_timeout_minutes" => 75, "job_sha256" => "c04ef57fff8bfcc60975f428005686d52b46f158dbb0a9d6389ccdf8eee450ab", "require_debug_env" => false,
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
        "job_timeout_minutes" => 15, "job_sha256" => "2cc53ba32dbccf0cac74b8dfd2f05a8f3f75a82b0634502e430a373d32b8141b", "require_debug_env" => false,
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

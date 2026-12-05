# Exact PR phase gates and worker wiring. Main and nightly keep their full sweep.
module PrNextestWiring
  CACHE_MISS = "needs.changes.outputs.sweep_cache == ''"
  NOT_FULL = "needs.changes.outputs.sweep_cache != 'full'"

  def self.cache_gate(gate, condition = NOT_FULL)
    gate.sub("!github.event.pull_request.draft", "!github.event.pull_request.draft && #{condition}")
  end

  BUILD_GATE = "${{ !github.event.pull_request.draft && #{NOT_FULL} && !cancelled() && needs.changes.outputs.rust_build == 'true' }}"
  TEST_READY = "!github.event.pull_request.draft && !cancelled() && needs.changes.outputs.rust_tests == 'true' && needs.rust_build.result == 'success'"
  BUILT_GATE = cache_gate("${{ #{TEST_READY} }}")
  SCOPE_GATE = "${{ #{TEST_READY.sub(' && ', " && #{CACHE_MISS} && ")} && needs.rust_build.outputs.scope_workers != '[]' }}"
  SWEEP_GATE = "${{ #{TEST_READY.sub(' && ', " && #{CACHE_MISS} && ")} && (needs.rust_scope.result == 'success' || (needs.rust_scope.result == 'skipped' && needs.rust_build.outputs.scope_workers == '[]')) }}"
  EVIDENCE_GATE = "${{ !github.event.pull_request.draft && #{CACHE_MISS} && !cancelled() }}"
  NON_LIB_GATE = "${{ !github.event.pull_request.draft && #{CACHE_MISS} && !cancelled() && needs.changes.outputs.rust_tests == 'true' }}"
  MAIN_SWEEP_GATE = "${{ !cancelled() && needs.reuse_pr_sweep.outputs.reused != 'true' }}"
  CACHE_LOOKUP_SHA = "ed0a1c50b4c43f3f146d865354945a31202d2069a2bd072ee4cb887ec42c0096"
  MAIN_REUSE_JOB_SHA = "458b8160ad672732a639ff94fb458367ac23b29db093bad5ea5c0e39069e28cd"
  MAIN_JOB_SHA = {
    "rust_build" => "4c19720c96d8b8daa2b38929cc4109d8b5cffb32f12ab5abb4ab43434b9eb7d3",
    "rust_tests" => "6cfce0559200dd53bb98743f73210e8ed08e70be0675ae76b56405698af8bb84",
    "test_evidence" => "0a836e1ee2a6157a86f60474162bbbd9ae8de760115f30dddfe8b2365296163b",
  }.freeze
  NIGHTLY_JOB_SHA = {
    "rust_build" => "eeabbee340efc3c1324a87535cbe1016f2aae4b42efd66a6080cd51a901e5b38",
    "rust_tests" => "bbb2bc6740eb599b2ed71c991fe732dbc373b274abe17ed3f0fcdf4a509ea67e",
    "test_evidence" => "34e3bd34e6e0131b163d0d7560b71d3e37860ad38531b9d01ca0eddca6845386",
  }.freeze

  def self.matrix(job_id)
    output = job_id == "rust_scope" ? "scope_workers" : "full_workers"
    {"fail-fast" => false, "matrix" => {"worker" => "${{ fromJSON(needs.rust_build.outputs.#{output}) }}"}}
  end

  def self.targets(runner)
    {
      "rust_build" => {
        "label" => "nextest build and plan job", "name" => "Rust tests build and plan",
        "needs" => "changes", "if" => BUILD_GATE, "runs_on" => runner,
        "job_timeout_minutes" => 100, "job_sha256" => "5e3ad7e4b6173e4bd6c9915e5feb58e784a9c6847a6c8e2480053e67f0c8f760",
        "cargo_steps" => {
          "Disable remote compiler cache" => {
            "commands" => [%q{printf 'RUSTC_WRAPPER=\nSCCACHE_GHA_ENABLED=\nADK_CARGO_PRIORITY=1\n' >> "$GITHUB_ENV"}], "timeout_minutes" => nil,
            "if_condition" => "runner.environment == 'self-hosted'", "env" => {"BASH_ENV" => "/dev/null"},
          },
          "Check preinstalled cargo-nextest" => {
            "commands" => ['bash scripts/ci/preinstalled-tool.sh "$TOOL"'], "timeout_minutes" => nil,
            "if_condition" => "runner.environment == 'self-hosted'", "env" => {"BASH_ENV" => "/dev/null", "TOOL" => "cargo-nextest@0.9.149"},
          },
          "Check Rust test source wiring" => {"commands" => ["python3 scripts/ci/rust_test_sources.py check"], "timeout_minutes" => nil, "env" => {"BASH_ENV" => "/dev/null"}},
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
            "timeout_minutes" => 45, "env" => {"BASH_ENV" => "/dev/null", "GH_TOKEN" => "${{ github.token }}", "PR_HEAD_SHA" => "${{ github.event.pull_request.head.sha }}", "PR_FULL_SWEEP" => "${{ (github.base_ref == 'main' || startsWith(github.head_ref, 'land/')) && '1' || '0' }}"},
          },
        },
      },
      # The workers do not wait for it; the judge still requires it through N.
      "base_compare" => {
        "label" => "nextest base comparison job", "name" => "Rust tests base comparison",
        "needs" => %w[changes rust_build], "if" => BUILT_GATE, "runs_on" => "ubuntu-latest",
        "job_timeout_minutes" => 60, "job_sha256" => "f7fa255128a90d640ba5aa573d878f59163a6909a066c740110f711f5a661f95",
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
        "needs" => %w[changes rust_build], "if" => SCOPE_GATE, "runs_on" => "ubuntu-latest",
        "job_timeout_minutes" => 75, "job_sha256" => "90c37cd28c05f9f6ae77b4212f3cd5b055b02d841f653fa5a2ea0574bfd953ce", "require_debug_env" => false,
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
        "needs" => %w[changes rust_build rust_scope], "if" => SWEEP_GATE, "runs_on" => "ubuntu-latest",
        "job_timeout_minutes" => 75, "job_sha256" => "3c4e1c7da5659dfc7bd7bdb6536e4e9a691faf9f1596892e3617ccee38864c71", "require_debug_env" => false,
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
        "needs" => %w[changes rust_build rust_scope rust_tests], "if" => EVIDENCE_GATE, "runs_on" => "ubuntu-latest",
        "job_timeout_minutes" => 15, "job_sha256" => "b58dad72fbcee7b8f5f13ec95b7fa065be718111617f19121ce952e6815c6ecc", "require_debug_env" => false,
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

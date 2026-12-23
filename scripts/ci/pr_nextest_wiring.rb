# Exact PR phase gates and worker wiring. Main and nightly keep their full sweep.
require "json"
require "digest"
require "yaml"

module PrNextestWiring
  TRUSTED_PR = "github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == github.repository && github.event.pull_request.user.login != 'dependabot[bot]' && github.actor != 'dependabot[bot]'".freeze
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
  FAST_CHECKS = %w[fake_e2e lint scripts scripts_census scripts_contracts scripts_contracts2 scripts_contracts3
                   scripts_e2e scripts_guards dashboard test_non_lib].freeze
  WORKER_READY = ([TEST_READY] + FAST_CHECKS.map do |job|
    "(needs.#{job}.result == 'success' || needs.#{job}.result == 'skipped')"
  end).join(" && ")
  SCOPE_GATE = cache_gate("${{ #{WORKER_READY} && needs.rust_build.outputs.scope_workers != '[]' }}", CACHE_MISS)
  SWEEP_GATE = cache_gate("${{ #{WORKER_READY} && (needs.rust_scope.result == 'success' || (needs.rust_scope.result == 'skipped' && needs.rust_build.outputs.scope_workers == '[]')) }}", CACHE_MISS)
  EVIDENCE_GATE = cache_gate("${{ !github.event.pull_request.draft && !cancelled() && needs.changes.result != 'skipped' }}", CACHE_MISS)
  NON_LIB_GATE = cache_gate("${{ !github.event.pull_request.draft && !cancelled() && needs.changes.outputs.rust_tests == 'true' }}", CACHE_MISS)
  MAIN_SWEEP_GATE = "${{ !cancelled() && needs.reuse_pr_sweep.outputs.reused != 'true' }}"
  FULL_SCRIPT_SELECTOR = "${{ needs.changes.outputs.sweep_proof == 'true' && 'full-sweep' || needs.changes.result }}"
  PR_NEXTEST_SETUP_SHA = "7f1d9df62b3a116b827731aea18a8a807315e28972c99e70c1cc23c318a9bcab"
  SCRIPT_CHECKS_SETUP_SHA = "27d29775594978a504fc7d347ed1b836a63b484dc1683d33d6baa9e7e4c17cbf"
  CACHE_LOOKUP_SHA = "5cd76e03285ff8992afc4f6977748b55cd8ba875e01e741af5c543ed780fb3d5"
  MAIN_REUSE_JOB_SHA = "53b11d17605ab40be4521eeef7aef1237269a3b191f73b5789904aeb8a8005f1"

  EXTERNAL_ACTION = /\A([A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+(?:\/[^@\s]+)*)@[0-9a-fA-F]{40}\z/
  LOCAL_ACTION = /\A(?:\.\/|docker:\/\/).+\z/

  def self.pinned_action?(reference, action)
    reference.is_a?(String) && EXTERNAL_ACTION.match(reference)&.[](1) == action
  end

  def self.action_slots(job)
    return [] unless job.is_a?(Hash)

    [job, *Array(job["steps"])].select { |slot| slot.is_a?(Hash) && slot.key?("uses") }
  end

  def self.action_pin(jobs, action)
    references = jobs.values.flat_map { |job| action_slots(job) }.map { |slot| slot["uses"] }
                     .grep(/\A#{Regexp.escape(action)}(?:@|\z)/).uniq
    unless references.length == 1 && pinned_action?(references.first, action)
      raise ArgumentError, "expected one shared commit SHA for #{action}"
    end
    references.first
  end

  def self.action_name(reference)
    return reference if reference.is_a?(String) && LOCAL_ACTION.match?(reference)

    pin = EXTERNAL_ACTION.match(reference) if reference.is_a?(String)
    raise ArgumentError, "expected a full 40-character commit SHA for #{reference.inspect}" unless pin

    pin[1]
  end

  def self.yaml_values(node, key)
    return [] unless node.is_a?(Psych::Nodes::Mapping)

    node.children.each_slice(2).select { |name, _| name.is_a?(Psych::Nodes::Scalar) && name.value == key }
        .map(&:last)
  end

  def self.source_without_action_pins(source, job_node, first_line: 0)
    lines = source.lines
    steps = yaml_values(job_node, "steps").grep(Psych::Nodes::Sequence).flat_map(&:children)
    pins = [job_node, *steps].flat_map { |slot| yaml_values(slot, "uses") }.grep(Psych::Nodes::Scalar)
    pins.sort_by { |node| [node.start_line, -node.start_column] }.each do |node|
      next unless node.plain && node.tag.nil? && node.start_line == node.end_line

      reference = node.value
      action = action_name(reference)
      next if action == reference

      line = lines.fetch(node.start_line - first_line)
      column = node.start_column
      next unless line[column, reference.length] == reference

      suffix = line[(column + reference.length)..-1]
      suffix = suffix.sub(/\A([ \t]+#[ \t]+)v[0-9]+(?:\.[0-9]+){0,2}([ \t]*(?:\r?\n)?)\z/, '\1<release-version>\2')
      line[column..-1] = "#{action}@<commit-sha>#{suffix}"
    end
    lines.join
  end

  def self.composite_fingerprint(source)
    document = Psych.parse(source)
    runs = yaml_values(document && document.root, "runs").first
    Digest::SHA256.hexdigest(source_without_action_pins(source, runs))
  end

  def self.checkout_pair(action, depth)
    checkout = {"uses" => action, "with" => {"persist-credentials" => false, "fetch-depth" => depth}.compact}
    [
      checkout.merge("id" => "checkout", "timeout-minutes" => depth == 0 ? 3 : 2, "continue-on-error" => true),
      checkout.merge("name" => "Retry checkout", "if" => "steps.checkout.outcome != 'success'", "timeout-minutes" => 3),
    ]
  end

  def self.script_setup_step(shard)
    inputs = {}
    inputs["quality-tools"] = "true" if shard == "guards"
    tool = {"guards" => "shellcheck", "contracts" => "zsh"}[shard]
    inputs["apt-tool"] = tool if tool
    step = {"name" => "Setup script checks environment", "uses" => "./.github/actions/script-checks-setup"}
    inputs.empty? ? step : step.merge("with" => inputs)
  end

  def self.memory_steps(json, upload_action)
    JSON.parse(json).each_value do |step|
      step["uses"] = upload_action if step["uses"] == "actions/upload-artifact"
    end
  end

  def self.job_fingerprint(job)
    shape = canonical_yaml(job)
    action_slots(shape).each { |slot| slot["uses"] = action_name(slot["uses"]) }
    Digest::SHA256.hexdigest(JSON.generate(shape))
  end

  FAKE_WORKFLOW = ".github/workflows/fake-e2e.yml"
  MAIN_FAKE = {"needs" => "reuse_pr_sweep", "if" => MAIN_SWEEP_GATE, "uses" => "./#{FAKE_WORKFLOW}"}.freeze
  PR_FAKE = MAIN_FAKE.merge(
    "needs" => "changes",
    "if" => "${{ !github.event.pull_request.draft && needs.changes.outputs.sweep_cache == '' && needs.changes.outputs.rust_tests == 'true' }}",
  ).freeze

  def self.check_fake_e2e(main_jobs, pr_jobs, workflow, errors)
    errors << "CI Main must require fake E2E unless a PR sweep was reused" unless main_jobs["fake_e2e"] == MAIN_FAKE
    errors << "CI PR must run fake E2E on Rust changes" unless pr_jobs["fake_e2e"] == PR_FAKE
    jobs = workflow.fetch("jobs")
    expected = {
      "test" => "ade1a18a802f82d00d2b6880b83af5e1f3ca4dfa0c161b84db08dc5d2713b359",
    }
    errors << "fake E2E must retain its build and test contract" unless jobs.transform_values { |job| job_fingerprint(job) } == expected
  end

  SHARED_SCCACHE = {
    "name" => "Enable remote sccache on exact archive hit",
    "if" => "steps.cargo_cache.outputs.cache-hit == 'true' && env.RUSTC_WRAPPER == 'sccache'",
    "run" => 'echo "SCCACHE_GHA_ENABLED=true" >> "$GITHUB_ENV"',
  }.freeze

  def self.check_shared_sccache(main, pr, fake, errors)
    [main, fake].each do |workflow|
      mode = "${{ github.ref == 'refs/heads/main' && github.event_name != 'pull_request' && 'READ_WRITE' || 'READ_ONLY' }}"
      errors << "only main may write remote sccache" unless workflow.dig("env", "SCCACHE_GHA_RW_MODE") == mode
    end
    [[main, %w[scripts test_non_lib]], [pr, %w[scripts test_non_lib]], [fake, %w[test]]].each do |workflow, ids|
      ids.each do |id|
        job = workflow.fetch("jobs", {}).fetch(id, {})
        steps = Array(job["steps"])
        index = steps.index { |step| step["id"] == "cargo_cache" && pinned_action?(step["uses"], "Swatinem/rust-cache") &&
          step.dig("with", "shared-key") == "cargo-target-debug0-v1" && step.dig("with", "cmd-format") == "env -u RUSTC_WRAPPER {0}" }
        writes = steps.grep(Hash).select { |step| step.to_s.match?(/SCCACHE_GHA_(?:ENABLED|RW_MODE)/) }
        overrides = job.fetch("env", {}).keys & %w[SCCACHE_GHA_ENABLED SCCACHE_GHA_RW_MODE]
        unless index && steps[index + 1] == SHARED_SCCACHE && writes == [SHARED_SCCACHE] && overrides.empty? && !workflow.dig("env", "SCCACHE_GHA_ENABLED")
          errors << "job #{id} must enable remote sccache only on the exact shared archive hit with a working wrapper"
        end
      end
    end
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

  MAIN_JOB_SHA = {
    "rust_build" => "287c8923b8a574c612ce70b318bcaa835c67efde03ffb247d53769087875c778",
    "rust_tests" => "b21c42052e4f7347f773e72bcdf7c7fca91fac84573acb590196375b3fd46437",
    "test_inventory" => "b66c38c336579175fe749ca2315299cf24bd3bcb8a1bf05d900d1acda2e89aff",
    "test_evidence" => "1468037786d017d3f0fa2812fb9cb306774a25de37b4f8bec1b8a053807a28c0",
  }.freeze
  NIGHTLY_JOB_SHA = {
    "rust_build" => "ff63ee1436047d478e968c2341c027c317bfe2ef2d6c7a1319eb530809d73e1c",
    "rust_tests" => "5c79a859a07be820f48b2301e0ea3ff3acc093f52110de367ce45920c83c8ef9",
    "test_evidence" => "7a2d327b5b62850cfeac118e581e9ff976453ca87acd4ae4b632d25642002d74",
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
        "job_timeout_minutes" => 100, "job_sha256" => "ca520733a36390e5d06f8d3a0866486466c598f8d3e5ad7cd78d943449e4b50c",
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
        "job_timeout_minutes" => 60, "job_sha256" => "2642ebce717d49ba3f63650443218cfb105964d587018f3fcd7d825da80c7526",
        "cargo_steps" => {
          "Verify compiled Rust test inventory" => {
            "commands" => [
              'NEXTEST_DIR="$RUNNER_TEMP/nextest"',
              'python3 scripts/check_relay_authority_contract.py --nextest-list "$NEXTEST_DIR/universe.json"',
              'python3 scripts/ci/rust_test_sources.py compare --platform linux --list "$NEXTEST_DIR/universe.json" \\',
              '--json-out "$NEXTEST_DIR/compare.json"',
            ],
            "timeout_minutes" => 5, "env" => {"BASH_ENV" => "/dev/null"},
          },
          # Dropping this step or changing its argv (a report-only diff) is rejected here.
          "Compare tests with the comparison base" => {
            "commands" => ['bash scripts/ci/nextest-base-diff.sh "$RUNNER_TEMP/nextest"'], "timeout_minutes" => 40,
            "env" => {"BASH_ENV" => "/dev/null", "GH_TOKEN" => "${{ github.token }}", "PR_HEAD_SHA" => "${{ github.event.pull_request.head.sha }}"},
          },
        },
      },
      "rust_scope" => {
        "label" => "nextest worker job", "name" => "Rust tests (worker ${{ matrix.worker }})",
        "needs" => %w[changes rust_build] + FAST_CHECKS, "if" => SCOPE_GATE, "runs_on" => WORKER_RUNNER,
        "job_timeout_minutes" => 75, "job_sha256" => "62d77afd63fdb582e22dab6a2d691cd0267b25063eb2a56d47c8fefff51119cb", "require_debug_env" => false,
        "cargo_steps" => {
          "Verify archive and plan" => {
            "commands" => ['python3 scripts/ci/nextest_ci.py verify-archive --plan "$RUNNER_TEMP/nextest/plan/plan.json" --worker ${{ matrix.worker }} --archive "$RUNNER_TEMP/nextest/lib-tests.tar.zst" --config "$RUNNER_TEMP/nextest/plan/worker-${{ matrix.worker }}.toml" --sha "$GITHUB_SHA" --record "$RUNNER_TEMP/nextest-result"'],
            "timeout_minutes" => nil, "env" => {"BASH_ENV" => "/dev/null"},
          },
          "Run planned tests" => {
            "commands" => ['bash scripts/ci/nextest-pr-worker.sh ${{ matrix.worker }} scope'],
            "timeout_minutes" => 60, "env" => {"BASH_ENV" => "/dev/null", "ADK_TEST_HERDR_BIN" => "${{ steps.setup.outputs.herdr-bin }}",
              "BASE_SHA" => "${{ github.event.pull_request.base.sha }}", "GH_TOKEN" => "${{ github.token }}"},
          },
        },
      },
      "rust_tests" => {
        "label" => "nextest worker job", "name" => "Rust tests (worker ${{ matrix.worker }})",
        "needs" => %w[changes rust_build rust_scope] + FAST_CHECKS, "if" => SWEEP_GATE, "runs_on" => WORKER_RUNNER,
        "job_timeout_minutes" => 75, "job_sha256" => "eb7507d2bb03e0a40aaea02ed76bc6749d439ccda4f379ac556baa0043598acf", "require_debug_env" => false,
        "cargo_steps" => {
          "Verify archive and plan" => {
            "commands" => ['python3 scripts/ci/nextest_ci.py verify-archive --plan "$RUNNER_TEMP/nextest/plan/plan.json" --worker ${{ matrix.worker }} --archive "$RUNNER_TEMP/nextest/lib-tests.tar.zst" --config "$RUNNER_TEMP/nextest/plan/worker-${{ matrix.worker }}.toml" --sha "$GITHUB_SHA" --record "$RUNNER_TEMP/nextest-result"'],
            "timeout_minutes" => nil, "env" => {"BASH_ENV" => "/dev/null"},
          },
          "Run planned tests" => {
            "commands" => ['bash scripts/ci/nextest-pr-worker.sh ${{ matrix.worker }}'],
            "timeout_minutes" => 60, "env" => {"BASH_ENV" => "/dev/null", "ADK_TEST_HERDR_BIN" => "${{ steps.setup.outputs.herdr-bin }}",
              "BASE_SHA" => "${{ github.event.pull_request.base.sha }}", "GH_TOKEN" => "${{ github.token }}"},
          },
        },
      },
      "test_evidence" => {
        "label" => "nextest evidence job", "name" => "Rust tests evidence",
        "needs" => %w[changes rust_build rust_scope rust_tests], "if" => EVIDENCE_GATE, "runs_on" => "ubuntu-24.04",
        "job_timeout_minutes" => 15, "job_sha256" => "8143f9b0515ac9962475017cdd4d60a45d71c11eb660d4d2379c7c479f2ad0d8", "require_debug_env" => false,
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
            "env" => {"BASH_ENV" => "/dev/null", "BASE_SHA" => "${{ github.event.pull_request.base.sha }}",
                      "SCOPE_RESULT" => "${{ needs.rust_scope.result }}",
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
  def self.expected_raw_shard_job(shard, expected_script_check_execution, script_gate, checkout_action, jobs, upload_action)
    env = expected_script_check_execution["step_env"]
      .reject { |key, _| %w[ADK_LIB_TEST_ARTIFACT CARGO_PROFILE_DEV_DEBUG CARGO_PROFILE_TEST_DEBUG].include?(key) }
      .merge("SCRIPT_CHECK_SHARD" => shard).merge(GeneratedArtifactSteps.env(shard))
    env = env.merge("PR_CAP_MODE" => "${{ vars.PR_CAP_MODE || 'enforce' }}") if shard == "census"
    env = env.merge("CARGO_PROFILE_DEV_DEBUG" => "0", "CARGO_PROFILE_TEST_DEBUG" => "0") if shard == "windows"
    timeout = %w[contracts contracts2 contracts3].include?(shard) ? "60" : "45"
    timeout = "12" if shard == "windows"
    depth = %w[census contracts contracts2 guards e2e].include?(shard) ? "0" : "2"
    windows_steps = if shard == "windows"
      rust_action = action_pin(jobs.slice("rust_build"), "dtolnay/rust-toolchain")
      rust_cache = action_pin(jobs.slice("rust_build"), "Swatinem/rust-cache")
      mingw_cache = action_pin(jobs, "actions/cache")
      [
        {"id" => "mingw_image", "if" => "runner.environment == 'github-hosted'", "uses" => "./.github/actions/runner-image"},
        {"name" => "Cache MinGW packages", "if" => "runner.environment == 'github-hosted'", "uses" => mingw_cache,
         "with" => {"path" => "${{ runner.temp }}/mingw-apt/*.deb", "restore-keys" => "mingw-ubuntu-24.04-", "key" => "mingw-ubuntu-24.04-${{ steps.mingw_image.outputs.version }}-${{ runner.arch }}-${{ hashFiles('scripts/ci/windows_cross_check.py') }}"}},
        {"name" => "Install Rust toolchain", "uses" => rust_action, "with" => {"toolchain" => "1.94.1"}},
        {"name" => "Setup sccache", "uses" => "./.github/actions/sccache-or-nothing", "with" => {"enabled" => "${{ runner.environment == 'github-hosted' }}"}},
        {"name" => "Cache Cargo dependencies", "if" => "runner.environment == 'github-hosted'", "uses" => rust_cache, "env" => {"CARGO_BUILD_JOBS" => "2", "CARGO_PROFILE_DEV_DEBUG" => "0", "CARGO_PROFILE_TEST_DEBUG" => "0"}, "with" => {"cache-targets" => "true", "cache-bin" => "false", "shared-key" => "cargo-target-debug0-v1", "save-if" => "false"}},
        {"name" => "Ensure swap", "if" => "runner.environment == 'github-hosted'", "uses" => "./.github/actions/ensure-swap"},
      ]
    else
      []
    end
    census_tail = shard == "census" ? [{"name" => "Upload giant-file progress evidence", "if" => "always()", "continue-on-error" => "true", "timeout-minutes" => "10", "uses" => upload_action, "with" => {"path" => "target/giant-file-progress/evidence.json"}}] : []
    raw_job = {
      "name" => "Script checks runner (#{shard})", "needs" => "changes", "if" => script_gate,
      "runs-on" => SCRIPTS_RUNNER, "timeout-minutes" => timeout,
      "steps" => [
        {"uses" => checkout_action, "with" => {"fetch-depth" => depth, "persist-credentials" => "false"}},
        *windows_steps, script_setup_step(shard),
        {"name" => "Run script checks", "shell" => "bash", "run" => "./scripts/ci-script-checks.sh", "env" => env},
      ] + census_tail + GeneratedArtifactSteps.tail(shard, "pr", upload_action, raw: true),
    }
    [raw_job, env, timeout]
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

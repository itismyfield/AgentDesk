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

  SCRIPT_GATES = SCRIPT_JOBS.transform_values do |shard|
    compile = shard == "windows" ? " && needs.changes.outputs.rust_compile == 'true'" : ""
    cache_gate("${{ !github.event.pull_request.draft && !cancelled() && needs.changes.result != 'skipped'#{compile} }}")
  end.freeze

  BUILD_GATE = cache_gate("${{ !github.event.pull_request.draft && !cancelled() && needs.changes.outputs.rust_build == 'true' }}")
  TEST_READY = "!github.event.pull_request.draft && !cancelled() && needs.changes.outputs.rust_tests == 'true' && needs.rust_build.result == 'success'"
  BUILT_GATE = cache_gate("${{ #{TEST_READY} }}")
  SCOPE_GATE = cache_gate("${{ #{TEST_READY} && needs.rust_build.outputs.scope_workers != '[]' }}", CACHE_MISS)
  SWEEP_GATE = cache_gate("${{ #{TEST_READY} }}", CACHE_MISS)
  EVIDENCE_GATE = cache_gate("${{ !github.event.pull_request.draft && !cancelled() && needs.changes.result != 'skipped' }}", CACHE_MISS)
  MAIN_SWEEP_GATE = "${{ inputs.red_tests == '' && !cancelled() && needs.reuse_pr_sweep.outputs.reused != 'true' }}"
  FULL_SCRIPT_SELECTOR = "${{ needs.changes.outputs.sweep_proof == 'true' && 'full-sweep' || needs.changes.result }}"
  PR_NEXTEST_SETUP_SHA = "a9923dba64fb2aaf8cd1be79ce9fb4f45e867ff7c90c4f2a05a256b63a802270"
  SCRIPT_CHECKS_SETUP_SHA = "3ff228f6f4934a8eadaf71391e7b59ed6f4a9e961a67e89e35958a9ff05d8c6f"
  CACHE_LOOKUP_SHA = "e38c7fa4901b8da274f161e974f1853a397e2f313d516d4d7bc506f493c9e656"
  MAIN_REUSE_JOB_SHA = "a56db868b9bbbfbb0e0eab30b32db48b2600d2c682f03a0ec16217a36f8168ca"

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
      "test" => "eb0a5400d7198df23fcf8faea93005317bda776f9400ee3c3e0600ff0aac69e1",
    }
    errors << "fake E2E must retain its build and test contract" unless jobs.transform_values { |job| job_fingerprint(job) } == expected
  end

  SHARED_SCCACHE = {
    "name" => "Enable remote sccache on exact archive hit",
    "if" => "steps.cargo_cache.outputs.cache-hit == 'true' && env.RUSTC_WRAPPER == 'sccache'",
    "run" => 'echo "SCCACHE_GHA_ENABLED=true" >> "$GITHUB_ENV"',
  }.freeze

  def self.check_shared_sccache(main, pr, fake, errors)
    mode = "${{ github.ref == 'refs/heads/main' && github.event_name != 'pull_request' && 'READ_WRITE' || 'READ_ONLY' }}"
    errors << "only main scripts may write remote sccache" unless [main, fake].map { |workflow| workflow.dig("env", "SCCACHE_GHA_RW_MODE") } == [mode, "READ_ONLY"]
    [[main, %w[scripts]], [pr, %w[scripts]], [fake, %w[test]]].each do |workflow, ids|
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
    "red_tests" => "9f0935d75330d31c29daf73e92ab448039cf7d4ce4717967596f1a076b3cec5f",
    "rust_build" => "279f60548e2a66316e85119859272682e97a9648762261004c5cd4e369dabd6b",
    "rust_tests" => "e1a031b3eb88acf2981166049ac4b8bb96fbe34bc9cd498555e7de259e6af611",
    "test_inventory" => "f9e4375cb1e5adda209d56a30cbfd7e982bc9b06eb99c6d2c0a2872cbccf220d",
    "test_evidence" => "1468037786d017d3f0fa2812fb9cb306774a25de37b4f8bec1b8a053807a28c0",
  }.freeze
  NIGHTLY_JOB_SHA = {
    "rust_build" => "9aa2fe581eb7655cec02ffc5a7242b89d5787a617e8b129024bf336d9bd79913",
    "rust_tests" => "a3c0c47070e538d156cebc1f0d4d69b9bdf9945a68a69d73ce56da9f1bb65b26",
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
        "job_timeout_minutes" => 60, "job_sha256" => "f7b03579cef9a328ddf22be73500e4e98a1e0ee97c4e8f9a22682684185ed51f", "require_debug_env" => false,
        "cargo_steps" => {
          "Verify compiled Rust test inventory" => {
            "commands" => [
              'NEXTEST_DIR="$RUNNER_TEMP/nextest"',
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
        "needs" => %w[changes rust_build], "if" => SCOPE_GATE, "runs_on" => WORKER_RUNNER,
        "job_timeout_minutes" => 75, "job_sha256" => "74c641752303dd7870ae3da8cf4644c11f510981176a7e612d9c421c231f191e", "require_debug_env" => false,
        "cargo_steps" => {
          "Verify archive and plan" => {
            "commands" => ['python3 scripts/ci/nextest_ci.py verify-archive --plan "$RUNNER_TEMP/nextest/plan/plan.json" --worker ${{ matrix.worker }} --archive "$RUNNER_TEMP/nextest/lib-tests.tar.zst" --config "$RUNNER_TEMP/nextest/plan/worker-${{ matrix.worker }}.toml" --sha "$GITHUB_SHA" --record "$RUNNER_TEMP/nextest-result"'],
            "timeout_minutes" => nil, "env" => {"BASH_ENV" => "/dev/null"},
          },
          "Run planned tests" => {
            "commands" => ['bash scripts/ci/nextest-pr-worker.sh ${{ matrix.worker }} scope'],
            "timeout_minutes" => 60, "env" => {"BASH_ENV" => "/dev/null", "ADK_TEST_HC_BIN" => "${{ steps.setup.outputs.hc-bin }}",
              "BASE_SHA" => "${{ github.event.pull_request.base.sha }}", "GH_TOKEN" => "${{ github.token }}"},
          },
        },
      },
      "rust_tests" => {
        "label" => "nextest worker job", "name" => "Rust tests (worker ${{ matrix.worker }})",
        "needs" => %w[changes rust_build], "if" => SWEEP_GATE, "runs_on" => WORKER_RUNNER,
        "job_timeout_minutes" => 75, "job_sha256" => "cc4a08f04751f6c1539e88e73d4fd2b8953bff0aedc17ee9ff314f4eaddeb5a9", "require_debug_env" => false,
        "cargo_steps" => {
          "Verify archive and plan" => {
            "commands" => ['python3 scripts/ci/nextest_ci.py verify-archive --plan "$RUNNER_TEMP/nextest/plan/plan.json" --worker ${{ matrix.worker }} --archive "$RUNNER_TEMP/nextest/lib-tests.tar.zst" --config "$RUNNER_TEMP/nextest/plan/worker-${{ matrix.worker }}.toml" --sha "$GITHUB_SHA" --record "$RUNNER_TEMP/nextest-result"'],
            "timeout_minutes" => nil, "env" => {"BASH_ENV" => "/dev/null"},
          },
          "Run planned tests" => {
            "commands" => ['bash scripts/ci/nextest-pr-worker.sh ${{ matrix.worker }}'],
            "timeout_minutes" => 60, "env" => {"BASH_ENV" => "/dev/null", "ADK_TEST_HC_BIN" => "${{ steps.setup.outputs.hc-bin }}",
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
      .merge("SCRIPT_CHECK_SHARD" => shard)
    env = env.merge("PR_CAP_MODE" => "${{ vars.PR_CAP_MODE || 'enforce' }}") if shard == "guards"
    env = env.merge("CARGO_PROFILE_DEV_DEBUG" => "0", "CARGO_PROFILE_TEST_DEBUG" => "0") if shard == "windows"
    timeout = {"contracts" => "60", "windows" => "12"}.fetch(shard, "45")
    depth = %w[guards contracts].include?(shard) ? "0" : "2"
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
    evidence_tail = shard == "guards" ? [{"name" => "Upload giant-file progress evidence", "if" => "always()", "continue-on-error" => "true", "timeout-minutes" => "10", "uses" => upload_action, "with" => {"path" => "target/giant-file-progress/evidence.json"}}] : []
    raw_job = {
      "name" => "Script checks runner (#{shard})", "needs" => "changes", "if" => script_gate,
      "runs-on" => SCRIPTS_RUNNER, "timeout-minutes" => timeout,
      "steps" => [
        {"uses" => checkout_action, "with" => {"fetch-depth" => depth, "persist-credentials" => "false"}},
        *windows_steps, script_setup_step(shard),
        {"name" => "Run script checks", "shell" => "bash", "run" => "./scripts/ci-script-checks.sh", "env" => env},
      ] + evidence_tail + GeneratedArtifactSteps.tail(shard, "pr", upload_action, raw: true),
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

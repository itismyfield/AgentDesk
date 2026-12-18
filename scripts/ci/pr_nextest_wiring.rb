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
  SCOPE_GATE = cache_gate("${{ #{TEST_READY} && needs.rust_build.outputs.scope_workers != '[]' }}", CACHE_MISS)
  SWEEP_GATE = cache_gate("${{ #{TEST_READY} && (needs.rust_scope.result == 'success' || (needs.rust_scope.result == 'skipped' && needs.rust_build.outputs.scope_workers == '[]')) }}", CACHE_MISS)
  EVIDENCE_GATE = cache_gate("${{ !github.event.pull_request.draft && !cancelled() }}", CACHE_MISS)
  NON_LIB_GATE = cache_gate("${{ !github.event.pull_request.draft && !cancelled() && needs.changes.outputs.rust_tests == 'true' }}", CACHE_MISS)
  MAIN_SWEEP_GATE = "${{ !cancelled() && needs.reuse_pr_sweep.outputs.reused != 'true' }}"
  FULL_SCRIPT_SELECTOR = "${{ needs.changes.outputs.sweep_proof == 'true' && 'full-sweep' || needs.changes.result }}"
  PR_NEXTEST_SETUP_SHA = "7f1d9df62b3a116b827731aea18a8a807315e28972c99e70c1cc23c318a9bcab"
  CACHE_LOOKUP_SHA = "5cd76e03285ff8992afc4f6977748b55cd8ba875e01e741af5c543ed780fb3d5"
  MAIN_REUSE_JOB_SHA = "fd2811464df9c29535a06b2444d7569726d33a728b385f46f7c501223033d9a4"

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

  def self.script_python_steps(shard, python_action)
    options = {"python-version" => "3.11"}
    install = "python3 -m pip install --disable-pip-version-check pyyaml"
    if shard == "guards"
      lock = "scripts/ci/python-quality-requirements.txt"
      options.merge!("cache" => "pip", "cache-dependency-path" => lock)
      install += " -r #{lock}"
    end
    [
      {"name" => "Setup Python for script checks", "uses" => python_action, "with" => options},
      {"name" => "Install script-test Python deps", "run" => install},
    ]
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

  def self.fake_uploads(action)
    binaries = {"name" => "Upload fake E2E binaries", "uses" => action, "with" => {
      "name" => "fake-e2e-bin", "path" => "${{ runner.temp }}/fake-e2e-bin",
      "if-no-files-found" => "error", "retention-days" => 1, "compression-level" => 0, "overwrite" => true}}
    {
      "test_non_lib" => [binaries.merge("continue-on-error" => true)],
      "pr_fake_build" => [{"name" => binaries["name"], "if" => "needs.test_non_lib.result == 'skipped'", **binaries.except("name")}],
      "pr_fake_e2e" => [{"name" => "Upload fake E2E evidence", "if" => "failure() || cancelled()", "uses" => action,
        "with" => {"name" => "fake-e2e-evidence-${{ github.run_attempt }}", "path" => "${{ runner.temp }}/fake-e2e-evidence",
          "if-no-files-found" => "error", "retention-days" => 7}}],
    }
  end

  def self.with_fake_e2e(job, action, jobs, errors)
    {
      "pr_fake_build" => "1ad0e6549956f7998e1f0fb5fab2da835204fefc54f6b743c65c2ce3e3e10b15",
      "pr_fake_e2e" => "f36f8409c9d3604ffc0333673dbbf22cf0ee508f5973a1a2b3ace9e150b94096",
    }.each do |id, digest|
      errors << "#{id} must retain its advisory job contract" unless jobs[id] && job_fingerprint(jobs[id]) == digest
    end
    steps = job.fetch("steps").dup
    build = {"name" => "Prepare fake E2E binaries", "continue-on-error" => true, "run" => "bash scripts/ci/prepare-fake-e2e.sh reuse"}
    index = steps.index { |step| step["name"] == "sccache stats" }
    job.merge("steps" => steps.insert(index || steps.size, build, *fake_uploads(action).fetch("test_non_lib")))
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
    "rust_build" => "3e2bb4de51e9b9144ea981630dfc69dffc5a87d38c3b7f2f0731d62b7a9c3c16",
    "rust_tests" => "f9b475c50d7e770ed55bd20af23f0acb1dba2e0e2c73544e5ef9df358dd1c253",
    "test_evidence" => "009428203ce04bb7158ec4497024ebeb5c27f3fb01006ad0538dc147d4dcd71f",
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
        "job_timeout_minutes" => 100, "job_sha256" => "693d6bd59a51818c33b862658c81f0e8aabd1eb28ffb316ca6151fc9afcc0344",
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
        "job_timeout_minutes" => 60, "job_sha256" => "d608b9ecb4468c520ea416fd05c679c2ab20dfa2c865a7dba87bd3b99d842756",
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
        "job_timeout_minutes" => 75, "job_sha256" => "74d8c7c154ac5b29b68852ccf79a14702e0bedac517fe8e725a2047f93d05eb0", "require_debug_env" => false,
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
        "job_timeout_minutes" => 75, "job_sha256" => "e7e46b38acfce256ab1c50c72aa37b97ccd237969a53598a81136bdc064b0529", "require_debug_env" => false,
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
        "job_timeout_minutes" => 15, "job_sha256" => "68bb2b7cb0f4969ac9d8c00dcb97434fe0e3da0e7abbbe5660ff948ea7b14a84", "require_debug_env" => false,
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

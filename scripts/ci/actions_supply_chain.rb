require "psych"

module ActionsSupplyChain
  PART = /[A-Za-z0-9_.-]+/
  PIN = /\A([A-Za-z0-9][A-Za-z0-9-]*\/#{PART}(?:\/#{PART})*)@([0-9a-fA-F]{40})\z/
  REUSABLE = /\A\.github\/workflows\/#{PART}\.ya?ml\z/
  CONTENTS = {"contents" => "read"}.freeze
  ACTIONS = CONTENTS.merge("actions" => "read").freeze
  PR_FILES = CONTENTS.merge("pull-requests" => "read").freeze
  SWEEP = ACTIONS.merge(PR_FILES).freeze
  TRIAGE = ACTIONS.merge("issues" => "write").freeze
  PERMISSIONS = {
    "ci-main.yml" => {"reuse_pr_sweep" => SWEEP, "rust_build" => ACTIONS},
    "ci-nightly.yml" => {"rust_build" => ACTIONS},
    "ci-pr.yml" => {"changes" => SWEEP, "rust_build" => ACTIONS, "base_compare" => ACTIONS, "relay_authority_mutations" => PR_FILES},
    "ci-pr-infra-retry.yml" => {"retry" => CONTENTS.merge("actions" => "write")},
    "main-ci-triage.yml" => {"triage" => TRIAGE, "nightly" => TRIAGE},
    "regen-docs.yml" => {"regen" => {"contents" => "write", "pull-requests" => "write"}},
    "release.yml" => {"native" => ACTIONS, "publish" => {"contents" => "write"}},
    "statecharts-tlc.yml" => {"report" => {"issues" => "write"}},
    "sync-runtime-guide.yml" => {"sync_runtime_guide" => {}},
  }.freeze

  def self.action_id(ref)
    PIN.match(ref.to_s)&.[](1) || ref
  end

  def self.step_identity(step)
    return step unless step.is_a?(Hash) && step.key?("uses")

    step.merge("uses" => action_id(step["uses"]))
  end

  def self.steps(job)
    Array(job.is_a?(Hash) ? job["steps"] : nil).map { |step| step_identity(step) }
  end

  def self.validate
    Validator.new.validate
  end

  class Validator
    def initialize
      @files = {}
      @pins = {}
    end

    def validate
      %w[.github .github/workflows .github/actions].each do |path|
        reject(path, nil, "must not be a symlink") if File.symlink?(path)
      end
      workflows = Dir.glob(".github/workflows/*.{yml,yaml}").sort
      reject(".github/workflows", nil, "no workflows to audit") if workflows.empty?

      workflows.each { |path| inspect_file(path, workflow: true) }
      Dir.glob("{action.yml,action.yaml,.github/actions/**/action.{yml,yaml}}").sort.each do |path|
        inspect_file(path, workflow: false)
      end
    end

    def reject(path, node, message)
      raise "#{path}:#{node ? node.start_line + 1 : 1}: #{message}"
    end

    def mapping(path, node)
      reject(path, node, "expected a YAML mapping") unless node.is_a?(Psych::Nodes::Mapping)
      node.children.each_slice(2).each_with_object({}) do |(key, value), result|
        unless key.is_a?(Psych::Nodes::Scalar) && key.value != "<<"
          reject(path, key, "YAML mapping keys must be explicit scalars, not merges")
        end
        reject(path, key, "duplicate YAML key #{key.value.inspect}") if result.key?(key.value)
        result[key.value] = value
      end
    end

    def validate_tree(path, node)
      if node.is_a?(Psych::Nodes::Alias) || (node.respond_to?(:tag) && node.tag)
        reject(path, node, "YAML aliases and explicit tags are not supported")
      end
      mapping(path, node) if node.is_a?(Psych::Nodes::Mapping)
      node.children&.each { |child| validate_tree(path, child) }
    end

    def local_file?(path)
      parts = path.split("/")
      return false unless parts.all? { |part| /\A#{PART}\z/.match?(part) && !%w[. ..].include?(part) }

      parent = nil
      parts.each do |part|
        parent = parent ? File.join(parent, part) : part
        return false if File.symlink?(parent)
      end
      File.file?(path)
    end

    def inspect_file(path, workflow:)
      return if @files[path]

      reject(path, nil, "must be a regular repository file, not a symlink") unless local_file?(path)
      stream = Psych.parse_stream(File.read(path), filename: path)
      reject(path, nil, "expected one YAML document") unless stream.children.length == 1
      root = stream.children.first.root
      document = mapping(path, root)
      validate_tree(path, root)
      @files[path] = true
      if workflow
        verify_permissions(path, root, document["permissions"], CONTENTS)
        mapping(path, document["jobs"]).each do |id, job|
          fields = mapping(path, job)
          expected = PERMISSIONS.fetch(File.basename(path), {}).fetch(id, nil)
          if expected || fields.key?("permissions")
            verify_permissions(path, job, fields["permissions"], expected || CONTENTS, empty_allowed: expected.nil?)
          end
          inspect_uses(path, fields["uses"], reusable: true) if fields.key?("uses")
          inspect_steps(path, fields["steps"]) if fields.key?("steps")
        end
      else
        runs = mapping(path, document["runs"])
        inspect_steps(path, runs["steps"]) if runs["using"]&.respond_to?(:value) && runs["using"].value == "composite"
      end
    end

    def verify_permissions(path, owner, node, expected, empty_allowed: false)
      values = node && mapping(path, node).transform_values { |value| value.respond_to?(:value) ? value.value : nil }
      return if values == expected || (empty_allowed && values == {})

      reject(path, node || owner, "permissions must be #{expected.inspect}, found #{values.inspect}")
    end

    def inspect_steps(path, node)
      reject(path, node, "expected a YAML step list") unless node.is_a?(Psych::Nodes::Sequence)
      node.children.each do |step|
        fields = mapping(path, step)
        next unless fields.key?("uses")

        name = inspect_uses(path, fields["uses"], reusable: false)
        next unless name&.casecmp?("actions/checkout")

        input = fields["with"] && mapping(path, fields["with"])["persist-credentials"]
        unless input.is_a?(Psych::Nodes::Scalar) && input.value == "false"
          reject(path, input || fields["uses"], "checkout requires persist-credentials: false")
        end
      end
    end

    def inspect_uses(path, node, reusable:)
      ref = node.value if node.is_a?(Psych::Nodes::Scalar)
      if ref&.start_with?("./")
        target = ref.delete_prefix("./")
        candidates = reusable ? [target].select { |file| REUSABLE.match?(file) } : [File.join(target, "action.yml"), File.join(target, "action.yaml")]
        candidates = %w[action.yml action.yaml] if ref == "./" && !reusable
        files = candidates.select { |file| local_file?(file) }
        reject(path, node, "unresolved or ambiguous local uses #{ref.inspect}") unless files.length == 1
        inspect_file(files.first, workflow: reusable)
        return
      end

      pin = PIN.match(ref.to_s)
      if !pin || pin[1].split("/").any? { |part| %w[. ..].include?(part) } ||
          (reusable && !REUSABLE.match?(pin[1].split("/", 3).last.to_s))
        reject(path, node, "external uses #{ref.inspect} requires an exact owner/repo path and full 40-character commit SHA")
      end

      dep = pin[1].split("/").first(2).join("/").downcase
      previous = @pins[dep]
      if previous && previous.first != pin[2].downcase
        reject(path, node, "inconsistent SHA for #{dep}, previously pinned at #{previous.last}")
      end
      @pins[dep] ||= [pin[2].downcase, "#{path}:#{node.start_line + 1}"]
      pin[1]
    end
  end
end

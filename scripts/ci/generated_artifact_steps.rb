# Exact workflow settings for the generated reports published by contracts jobs.
module GeneratedArtifactSteps
  DIRECTORY = "target/generated-contracts"
  REPORTS = {"statechart-index" => "statechart index", "user-feature-map" => "user feature map"}.freeze
  LANDING_CHECK = {
    "name" => "Check landed user feature map",
    "run" => "python3 scripts/generate_user_feature_map.py --validate --base-ref HEAD",
  }.freeze

  def self.env(shard)
    shard == "contracts" ? {"GENERATED_ARTIFACT_REPORT_DIR" => DIRECTORY} : {}
  end

  def self.uploads(workflow, raw: false)
    REPORTS.map do |slug, label|
      {
        "name" => "Upload #{label}",
        "uses" => "actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02",
        "with" => {
          "name" => "#{slug}-#{workflow}-${{ github.run_attempt }}",
          "path" => "#{DIRECTORY}/#{slug}/",
          "if-no-files-found" => "error",
          "retention-days" => raw ? "14" : 14,
        },
      }
    end
  end

  def self.tail(shard, workflow, raw: false)
    case shard
    when "contracts"
      steps = uploads(workflow, raw: raw)
      steps << LANDING_CHECK if workflow == "main"
      return steps
    when "e2e"
      return [] unless workflow == "pr"
      label = "Upload landing regeneration diff"
      artifact = {"name" => "landing-regeneration-${{ github.run_attempt }}", "path" => "target/landing-regen/", "if-no-files-found" => "error"}
    when "contracts2"
      label = "Upload maintainability audit artifact"
      name = workflow == "main" ? "maintainability-audit-main" : "maintainability-audit"
      artifact = {"name" => name, "path" => "target/maintainability-audit.yaml", "if-no-files-found" => "ignore"}
    else
      return []
    end

    step = {
      "name" => label, "if" => "always()", "timeout-minutes" => raw ? "10" : 10,
      "uses" => "actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02", "with" => artifact.merge("retention-days" => raw ? "14" : 14),
    }
    step["continue-on-error"] = raw ? "true" : true if workflow == "pr"
    [step]
  end
end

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

  def self.uploads(workflow, upload_action, raw: false)
    REPORTS.map do |slug, label|
      {
        "name" => "Upload #{label}",
        "uses" => upload_action,
        "with" => {
          "name" => "#{slug}-#{workflow}-${{ github.run_attempt }}",
          "path" => "#{DIRECTORY}/#{slug}/",
          "if-no-files-found" => "error",
          "retention-days" => raw ? "14" : 14,
        },
      }
    end
  end

  def self.tail(shard, workflow, upload_action, raw: false)
    case shard
    when "contracts"
      name = workflow == "main" ? "maintainability-audit-main" : "maintainability-audit"
      artifact = {"name" => name, "path" => "target/maintainability-audit.yaml", "if-no-files-found" => "ignore"}
      steps = uploads(workflow, upload_action, raw: raw)
      steps << always_upload("Upload maintainability audit artifact", artifact, workflow, upload_action, raw)
      steps << LANDING_CHECK if workflow == "main"
      steps
    when "guards"
      return [] unless workflow == "pr"
      artifact = {"name" => "landing-regeneration-${{ github.run_attempt }}", "path" => "target/landing-regen/", "if-no-files-found" => "error"}
      [always_upload("Upload landing regeneration diff", artifact, workflow, upload_action, raw)]
    else
      []
    end
  end

  def self.always_upload(label, artifact, workflow, upload_action, raw)
    step = {
      "name" => label, "if" => "always()", "timeout-minutes" => raw ? "10" : 10,
      "uses" => upload_action, "with" => artifact.merge("retention-days" => raw ? "14" : 14),
    }
    step["continue-on-error"] = raw ? "true" : true if workflow == "pr"
    step
  end
end

# Exact workflow settings for the audit report published by contracts jobs.
module GeneratedArtifactSteps
  def self.tail(shard, workflow, upload_action, raw: false)
    return [] unless shard == "contracts"
    step = {
      "name" => "Upload maintainability audit artifact", "if" => "always()", "timeout-minutes" => raw ? "10" : 10,
      "uses" => upload_action,
      "with" => {"name" => workflow == "main" ? "maintainability-audit-main" : "maintainability-audit",
                 "path" => "target/maintainability-audit.yaml", "if-no-files-found" => "ignore", "retention-days" => raw ? "14" : 14},
    }
    step["continue-on-error"] = raw ? "true" : true if workflow == "pr"
    [step]
  end
end

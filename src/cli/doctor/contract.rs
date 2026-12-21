use serde::Serialize;

pub(crate) const LATEST_STARTUP_DOCTOR_ENDPOINT: &str = "/api/doctor/startup/latest";

enum_labels!(
    #[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub(crate) enum Severity {
        Info => "info",
        Warning => "warning",
        Error => "error",
        Critical => "critical",
    }
    pub(crate) fn as_str(self) -> &'static str
);

enum_labels!(
    #[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub(crate) enum SecurityExposure {
        None => "none",
        LocalPath => "local_path",
        OperationalMetadata => "operational_metadata",
        CredentialMetadata => "credential_metadata",
        PublicSurface => "public_surface",
    }
    pub(crate) fn as_str(self) -> &'static str
);

enum_labels!(
    #[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub(crate) enum RunContext {
        ManualCli => "manual_cli",
        StartupOnce => "startup_once",
        RestartFollowup => "restart_followup",
    }
    pub(crate) fn as_str(self) -> &'static str
);

enum_labels!(
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum DoctorProfile {
        Quick => "quick",
        Deep => "deep",
        Security => "security",
    }
    pub(crate) fn as_str(self) -> &'static str
);

use serde::Serialize;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Severity {
    Info,
    Warning,
    Error,
    Critical,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SecurityExposure {
    None,
    LocalPath,
    OperationalMetadata,
    CredentialMetadata,
    PublicSurface,
}

enum_labels!(
    #[derive(Clone, Copy, Debug, Eq, PartialEq, clap::ValueEnum)]
    pub(crate) enum DoctorProfile {
        Quick => "quick",
        Deep => "deep",
        Security => "security",
    }
    pub(crate) fn as_str(self) -> &'static str
);

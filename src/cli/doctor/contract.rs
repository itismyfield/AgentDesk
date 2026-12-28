use serde::Serialize;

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
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum DoctorProfile {
        Quick => "quick",
        Deep => "deep",
        Security => "security",
    }
    pub(crate) fn as_str(self) -> &'static str
);

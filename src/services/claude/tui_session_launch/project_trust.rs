use std::path::Path;

pub(super) fn record_before_launch(_claude_home: Option<&Path>, _cwd: &Path) {}

#[cfg(test)]
#[path = "project_trust_tests.rs"]
mod project_trust_tests;

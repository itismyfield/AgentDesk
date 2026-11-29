//! Pre-fix behaviour: every launch resumes its session, whatever ended its earlier resumes.

pub fn resumable(_: Option<&sqlx::PgPool>, _: u64, _: &str, _: &str) -> bool {
    true
}

pub fn retired(_: &str, _: &str) -> Result<(), String> {
    Ok(())
}

pub fn started(_: &str, _: &str) {}

#[cfg(test)]
#[path = "resume_strikes_tests.rs"]
mod tests;

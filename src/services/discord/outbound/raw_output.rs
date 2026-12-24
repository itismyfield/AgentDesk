use poise::serenity_prelude as serenity;

pub trait RequestError {
    fn rejected(&self) -> bool;
}

impl RequestError for serenity::Error {
    fn rejected(&self) -> bool {
        matches!(self, serenity::Error::Http(error) if error.status_code().is_some_and(|s| rejected_status(s.as_u16())))
    }
}

fn rejected_status(status: u16) -> bool {
    matches!(status, 400 | 401 | 403 | 404 | 405 | 413 | 422 | 429)
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

#[cfg(test)]
#[path = "transport_observation_tests.rs"]
pub(in crate::services::discord) mod tests;

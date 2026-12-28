use poise::serenity_prelude as serenity;

use crate::domain::outbound::port::rejected_status;

pub fn certainly_unsent(error: &serenity::Error) -> bool {
    match error {
        serenity::Error::Model(_) => true,
        serenity::Error::Http(serenity::http::HttpError::Request(error)) => {
            error.is_connect() || error.is_builder()
        }
        serenity::Error::Http(error) => error
            .status_code()
            .is_some_and(|status| rejected_status(status.as_u16())),
        _ => false,
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

#[cfg(test)]
#[path = "transport_observation_tests.rs"]
pub(in crate::services::discord) mod tests;

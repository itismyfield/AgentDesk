#[cfg(unix)]
pub(in crate::services::discord) mod activation;
pub(in crate::services::discord) mod owner;
#[cfg(unix)]
pub(in crate::services::discord) mod recover;
#[cfg(unix)]
pub(in crate::services::discord) mod settle;
#[cfg(unix)]
pub(in crate::services::discord) mod store;

#[cfg(all(test, unix))]
#[path = "native_reaction_tests.rs"]
mod tests;

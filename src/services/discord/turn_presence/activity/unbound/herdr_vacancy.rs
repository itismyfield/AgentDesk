//! Read-only row witness that lets a quiet Herdr channel's Legacy row read as no session.
use super::*;
use sqlx::PgPool;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Vacancy;

pub(super) async fn collect(
    _: &PgPool,
    _: &ProviderKind,
    _: u64,
    _: &HostedLookup,
) -> Option<Result<Box<Vacancy>, String>> {
    None
}

use super::*;
use crate::config::snapshot_reader_support::{Fixture, isolated};

#[test]
fn auth_token_uses_snapshot_and_keeps_none() {
    isolated(|| {
        let fixture = Fixture::new();
        fixture.write("server: {auth_token: validated-token}");
        assert_eq!(auth_token().as_deref(), Some("validated-token"));
        fixture.install(
            "server: {auth_token: validated-token}",
            "server: {auth_token: disk-token}",
        );
        assert_eq!(auth_token().as_deref(), Some("validated-token"));
        fixture.reload();
        assert_eq!(auth_token().as_deref(), Some("disk-token"));
        fixture.install("server: {}", "server: {auth_token: ignored-token}");
        assert!(auth_token().is_none());
    });
}

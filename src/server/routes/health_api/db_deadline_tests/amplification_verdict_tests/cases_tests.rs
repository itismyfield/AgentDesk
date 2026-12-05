use super::isolated_pg_base;

#[test]
fn amplification_pg_guard_refuses_the_operator_port_remote_hosts_and_a_missing_base() {
    for refused in [
        None,
        Some("postgres://postgres@127.0.0.1:15432"),
        Some("postgres://postgres@10.0.0.5:55432"),
        Some("postgres://postgres@db.example:55432"),
        Some("postgres://postgres@127.0.0.1"),
    ] {
        assert!(isolated_pg_base(refused).is_err(), "{refused:?}");
    }
    for accepted in [
        "postgres://postgres@127.0.0.1:55432",
        "postgresql://user:pw@[::1]:6000/db",
    ] {
        assert_eq!(isolated_pg_base(Some(accepted)), Ok(()), "{accepted}");
    }
}

#[test]
fn test_instance_response_discards_unverified_blocks_and_refuses_a_failed_scope() {
    let normal = serde_json::json!({"status":"healthy","ok":true,"fully_recovered":true,
        "degraded_reasons":[],"test_instance":{"token":"synthetic-secret"}});
    let mut legacy = normal.clone();
    assert!(super::attach_test_instance(&mut legacy, Ok(None)));
    assert!(legacy.get("test_instance").is_none());
    assert_eq!(legacy["status"], "healthy");
    let mut refused = normal;
    assert!(!super::attach_test_instance(
        &mut refused,
        Err("synthetic-secret".into())
    ));
    assert!(refused.get("test_instance").is_none());
    assert_eq!(refused["status"], "unhealthy");
    assert_eq!(refused["ok"], false);
    assert_eq!(refused["fully_recovered"], false);
    assert_eq!(
        refused["degraded_reasons"],
        serde_json::json!(["test_instance_unverified"])
    );
    assert!(!refused.to_string().contains("synthetic-secret"));
}

#[test]
fn split_feedback_preserves_legacy_wire_shape() {
    let request = crate::decode_request(r#"{"type":"split","id":17}"#).unwrap();
    assert_eq!(request.id(), 17);
    assert_eq!(
        serde_json::to_value(request).unwrap(),
        serde_json::json!({"type":"split","id":17})
    );
}

#[test]
fn split_feedback_round_trips_each_role() {
    for role in ["review", "autoreview", "judge", "autojudge"] {
        let value = serde_json::json!({"type":"split","id":18,"feedback_role":role});
        let request = crate::decode_request(&value.to_string()).unwrap();
        assert_eq!(request.id(), 18);
        assert_eq!(serde_json::to_value(request).unwrap(), value);
    }
}

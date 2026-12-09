#[test]
fn served_oauth_label_extracts_only_oauth_labels() {
    assert_eq!(
        super::served_oauth_label("claude:work").as_deref(),
        Some("work")
    );
    assert_eq!(
        super::served_oauth_label("openai:fox").as_deref(),
        Some("fox")
    );
    assert_eq!(super::served_oauth_label("anthropic-api"), None);
    assert_eq!(super::served_oauth_label("claude"), None);
    assert_eq!(super::served_oauth_label("gemini:x"), None);
}

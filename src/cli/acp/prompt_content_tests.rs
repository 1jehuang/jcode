use super::*;

#[test]
fn prompt_from_params_accepts_text_images_and_resources() {
    let params = json!({
        "sessionId": "s1",
        "prompt": [
            {"type": "text", "text": "hello"},
            {"type": "image", "mimeType": "image/png", "data": "abc"},
            {"type": "resource", "resource": {"uri": "file:///tmp/a.rs", "text": "fn main(){}"}},
            {"type": "resource_link", "uri": "file:///tmp/b.rs", "name": "b.rs"}
        ]
    });
    let (text, images) = prompt_from_params(&params).unwrap();
    assert!(text.contains("hello"));
    assert!(text.contains("Embedded resource: file:///tmp/a.rs"));
    assert!(text.contains("Resource link: b.rs"));
    assert_eq!(images, vec![("image/png".to_string(), "abc".to_string())]);
}

#[test]
fn embedded_video_uses_attachment_order_and_leaves_other_resources_as_text() {
    let params = json!({"prompt": [
        {"type": "image", "mimeType": "image/png", "data": "aW1hZ2U="},
        {"type": "resource", "resource": {
            "uri": "file:///clip.webm", "mime_type": "Video/WebM; codecs=vp9", "blob": "GkXfow=="
        }},
        {"type": "resource", "resource": {
            "uri": "file:///notes.pdf", "mimeType": "application/pdf", "blob": "cGRm"
        }}
    ]});
    let (text, attachments) = prompt_from_params(&params).unwrap();
    assert_eq!(
        text,
        "[Embedded binary resource: file:///notes.pdf (application/pdf, 4 base64 bytes)]"
    );
    assert_eq!(
        attachments,
        vec![
            ("image/png".into(), "aW1hZ2U=".into()),
            ("video/webm".into(), "GkXfow==".into()),
        ]
    );
}

#[test]
fn untyped_blob_does_not_infer_video_from_uri() {
    let params = json!({"prompt": [{"type": "resource", "resource": {
        "uri": "file:///clip.webm", "blob": "GkXfow=="
    }}]});
    let (text, attachments) = prompt_from_params(&params).unwrap();
    assert!(attachments.is_empty());
    assert_eq!(
        text,
        "[Embedded binary resource: file:///clip.webm (application/octet-stream, 8 base64 bytes)]"
    );
}

#[test]
fn embedded_video_requires_a_valid_blob_without_reading_uri() {
    for blob in [Value::Null, json!("not base64!"), json!("GkXfow==")] {
        let params = json!({"prompt": [{"type": "resource", "resource": {
            "uri": "file:///demo.mp4", "mimeType": "video/mp4", "blob": blob
        }}]});
        assert!(prompt_from_params(&params).unwrap_err().contains("video"));
    }
}

use super::parse_sse_event;

/// Regression for #2087: a multibyte character split across transport
/// chunks must not decode to U+FFFD.
#[test]
fn multibyte_char_split_across_chunks_decodes_cleanly() {
    let payload = "event: content_block_delta\ndata: {\"text\":\"你好世界\"}\n\n";
    let bytes = payload.as_bytes();
    let split = payload.find('你').unwrap() + 1; // inside the 3-byte char
    let mut utf8 = jcode_base::util::Utf8StreamDecoder::new();
    let mut buffer = String::new();
    for chunk in [
        &bytes[..split],
        &bytes[split..split + 3],
        &bytes[split + 3..],
    ] {
        buffer.push_str(&utf8.decode(chunk));
    }
    let event = parse_sse_event(&mut buffer).expect("complete event");
    assert!(!event.data.contains('\u{FFFD}'));
    assert!(event.data.contains("你好世界"));
}

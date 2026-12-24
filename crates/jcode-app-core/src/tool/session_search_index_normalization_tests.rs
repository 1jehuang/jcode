use super::*;

fn reference_hashes(text: &str) -> HashSet<u32> {
    jcode_session_types::tokenize_prelowercased_session_search_text(&text.to_lowercase())
        .iter()
        .filter(|word| word.len() <= MAX_INDEX_TOKEN_LEN)
        .map(|word| hash_token(word))
        .collect()
}

#[test]
fn prelowercased_index_matches_legacy_hash_and_overflow_policy() {
    let mut texts = vec![
        "ALPHA alpha and THE 0 1 x xx\0\tΟΣ ΟΣΑ İİ İSTANBUL e\u{301} É".to_owned(),
        "z".repeat(MAX_INDEX_TOKEN_LEN + 1),
        "alpha ".repeat(1000),
    ];
    texts.push(
        (0..MAX_TOKENS_PER_FILE + 100)
            .map(|i| format!("token{i} "))
            .collect(),
    );
    for text in texts {
        let tokens = jcode_session_types::tokenize_session_search_query(&text.to_lowercase());
        let hashes: HashSet<_> = tokens
            .iter()
            .filter(|t| t.len() <= MAX_INDEX_TOKEN_LEN)
            .map(|t| hash_token(t))
            .collect();
        let overflow = hashes.len() > MAX_TOKENS_PER_FILE;
        let mut streamed = IndexTokens::new();
        assert_eq!(streamed.read(text.as_bytes()).is_none(), overflow);
        if overflow {
            assert_eq!(streamed.hashes.len(), MAX_TOKENS_PER_FILE + 1);
        } else {
            assert_eq!(streamed.hashes, hashes);
        }
    }
}

#[test]
fn every_byte_split_agrees_with_whole_string_normalization() {
    let mut streamed = IndexTokens::new();
    streamed.buf.truncate(256);
    for text in [
        "MixedCase 0 1 x 中 １ １２ İİ İSTANBUL ẞK 東京💡 déjà-vu",
        "ΟΣ ΟΣΑ ΑΣ'Α ΑΣ.Α ΑΣ:Α ΟΣ\u{301}Α ΣΣ AΣ\u{200d}'Α end",
        "01234567890123456789012345678901 012345678901234567890123456789012",
        "éééééééééééééééé ééééééééééééééééé Tail",
    ] {
        let expected = reference_hashes(text);
        for cut in 0..=text.len() {
            streamed.hashes.clear();
            // Put the first window boundary at each byte, including inside
            // scalars and the case-ignorable context around a Greek sigma.
            let pad = std::io::repeat(b' ').take((streamed.buf.len() - cut) as u64);
            streamed
                .read(pad.chain(text.as_bytes()))
                .expect("complete filter");
            assert_eq!(streamed.hashes, expected, "cut {cut} of {text:?}");
        }
    }
}

#[test]
fn huge_runs_and_duplicates_keep_bounded_scratch_and_still_index_the_tail() {
    let mut streamed = IndexTokens::new();
    let scratch = streamed.buf.as_ptr();
    let huge_run = || std::io::repeat(b'X').take(4 * 1024 * 1024 + 5);
    streamed.read(huge_run()).unwrap();
    assert!(streamed.hashes.is_empty());
    assert!(streamed.partial.len() > MAX_INDEX_TOKEN_LEN);
    assert!(streamed.partial.capacity() <= MAX_INDEX_TOKEN_LEN + 4);

    let duplicates = "duplicate ".repeat(MAX_TOKENS_PER_FILE + 1);
    streamed
        .read(
            duplicates
                .as_bytes()
                .chain(huge_run())
                .chain(" after".as_bytes()),
        )
        .unwrap();
    assert_eq!(streamed.hashes, reference_hashes("duplicate after"));
    assert_eq!(streamed.buf.as_ptr(), scratch);
    assert_eq!(streamed.buf.capacity(), INDEX_CHUNK_BYTES);
    assert!(streamed.hashes.capacity() < 64);
}

#[test]
fn invalid_utf8_and_unbounded_sigma_context_fail_open() {
    for invalid in [&b"prefix \xff suffix"[..], b"truncated \xe2\x82"] {
        assert!(IndexTokens::new().read(invalid).is_none());
    }
    let marks = "\u{301}".repeat(INDEX_CHUNK_BYTES);
    for text in [format!("ΑΣ{marks}Α"), format!("Α{marks}ΣΣ")] {
        assert!(IndexTokens::new().read(text.as_bytes()).is_none());
    }
}

#[test]
fn short_reads_retry_interruptions_and_reject_other_errors() {
    struct ByteReader<'a>(&'a [u8], bool);
    impl Read for ByteReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.1 = !self.1;
            if self.1 {
                return Err(ErrorKind::Interrupted.into());
            }
            self.0.read(&mut buf[..1])
        }
    }
    let text = "ΟΣ'Α mixed 🦀 Καλημέρα";
    let mut streamed = IndexTokens::new();
    streamed.read(ByteReader(text.as_bytes(), false)).unwrap();
    assert_eq!(streamed.hashes, reference_hashes(text));

    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(ErrorKind::UnexpectedEof.into())
        }
    }
    assert!(streamed.read(text.as_bytes().chain(Broken)).is_none());
}

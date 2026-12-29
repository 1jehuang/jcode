use super::*;

#[test]
fn all_opcodes_are_closed_and_channel_scoped() {
    for code in 0..=255u8 {
        // This table is an independent v1 compatibility fixture, not generated.
        let channel = match code {
            1..=7 => Some(Channel::Turn),
            16..=29 => Some(Channel::Worker),
            32..=33 => Some(Channel::Attach),
            48..=49 => Some(Channel::History),
            _ => None,
        };
        for c in [
            Channel::Turn,
            Channel::Worker,
            Channel::Attach,
            Channel::History,
        ] {
            for len in [0u32, 1, 4, 5, 7, 8, 9, 12, 13, 0x01020304, u32::MAX] {
                let [a, b, d, e] = len.to_be_bytes();
                let bytes = [code, a, b, d, e];
                let valid = Some(c) == channel
                    && match code {
                        1 => len == 0,
                        2 | 3 | 7 => true,
                        5 => len >= 5,
                        16..=18 => len == 8,
                        19..=22 | 26..=29 => len >= 8,
                        23 => len >= 9,
                        25 => len >= 13,
                        _ => len > 0,
                    };
                let n = len as usize;
                let result = decode_header(bytes, c, n);
                assert_eq!(valid, result.is_ok(), "{code} {c:?} {len}");
                if let Ok((tag, size)) = result {
                    assert_eq!(size, n);
                    assert_eq!(encode_header(tag, size).unwrap(), bytes);
                    if n != 0 {
                        assert!(decode_header(bytes, c, n - 1).is_err());
                    }
                }
            }
        }
    }
    #[cfg(target_pointer_width = "64")]
    assert!(encode_header(Tag::Text, 1usize << 32).is_err());
}

#[test]
fn attach_only_accepts_exact_bounded_pair() {
    let pair = encode_attach(b"first", b"second").unwrap();
    assert_eq!(
        decode_attach(&pair, pair.len()).unwrap(),
        (&b"first"[..], &b"second"[..])
    );
    for cut in 0..pair.len() {
        assert!(decode_attach(&pair[..cut], pair.len()).is_err());
        assert!(decode_attach(&pair, cut).is_err());
    }
    for (a, b) in [
        (Tag::Attached, Tag::Attached),
        (Tag::Runtime, Tag::Attached),
        (Tag::Head, Tag::Runtime),
    ] {
        let mut wrong = pair.clone();
        wrong[0] = a as u8;
        wrong[10] = b as u8;
        assert!(decode_attach(&wrong, wrong.len()).is_err());
    }
    let mut trailing = pair;
    trailing.push(0);
    assert!(decode_attach(&trailing, trailing.len()).is_err());
}

#[test]
fn binary_frames_preserve_text_and_end_boundaries() {
    let text = "汉字\r\n\0data: {\"type\":\"end\"}\n\n";
    let mut wire = vec![];
    append(&mut wire, Tag::Text, text.as_bytes()).unwrap();
    let first = wire.len();
    wire.extend(end("200 OK", text).unwrap());
    for n in 0..first {
        let mut input = &wire[..n];
        assert!(take(&mut input, Channel::Turn, wire.len()).is_err());
        assert_eq!(input, &wire[..n]);
    }
    let mut input = wire.as_slice();
    let (tag, bytes) = take(&mut input, Channel::Turn, wire.len()).unwrap();
    assert_eq!(turn(tag, bytes).unwrap(), Turn::Text { text, legacy: true });
    let (tag, bytes) = take(&mut input, Channel::Turn, wire.len()).unwrap();
    assert_eq!(
        turn(tag, bytes).unwrap(),
        Turn::End {
            status: "200 OK",
            body: text
        }
    );
    assert!(input.is_empty());
    assert!(turn(Tag::Text, &[255]).is_err());
    assert!(turn(Tag::End, b"200 OK").is_err());
    assert!(turn(Tag::End, b"200 OK\0").is_err());
    assert!(turn(Tag::WorkerJson, b"{}").is_err());
}

#[test]
fn compact_only_on_an_exact_delta_and_explicit_offer() {
    for a in [false, true] {
        for b in [false, true] {
            assert_eq!(stream(a, b), a && b);
            for c in [false, true] {
                assert_eq!(compact(a, b, c), a && !b && c);
            }
        }
    }
}

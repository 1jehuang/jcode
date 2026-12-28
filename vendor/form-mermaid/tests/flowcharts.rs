use form_mermaid::{MAX_INPUT, render};

#[test]
fn emits_the_exact_checked_filter_bytes() {
    for (source, expected) in [
        (
            include_str!("fixtures/chat.mmd"),
            include_str!("fixtures/chat.svg"),
        ),
        (
            include_str!("fixtures/retry.mmd"),
            include_str!("fixtures/retry.svg"),
        ),
        (
            include_str!("fixtures/build.mmd"),
            include_str!("fixtures/build.svg"),
        ),
        (
            include_str!("fixtures/labels.mmd"),
            include_str!("fixtures/labels.svg"),
        ),
    ] {
        let actual = String::from_utf8(render(source).unwrap()).unwrap();
        assert_eq!(actual, expected);
    }
}

#[test]
fn labels_are_text_not_svg() {
    let svg = String::from_utf8(
        render("graph RL; A[\"<image href='bad'/> & ok\"] -->|\"a > b\"| B(Done)").unwrap(),
    )
    .unwrap();
    assert!(svg.contains("&lt;image") && svg.contains("&amp; ok"));
    assert!(svg.contains("a &gt; b"));
    assert!(!svg.contains("<image"));
}

#[test]
fn preserve_directions_links_and_parallel_edges() {
    let td = render("graph TD; A-->B").unwrap();
    assert_eq!(td, render("flowchart TB\r\nA --> B\r\n").unwrap());
    for direction in ["TB", "BT", "LR", "RL"] {
        let src = format!(
            "flowchart {direction}\nA((Start)) --> B{{Ok?}}\nB -- yes --> C([End])\nB -->|No| A\nB ==> C"
        );
        let svg = String::from_utf8(render(&src).unwrap()).unwrap();
        assert_eq!(svg.matches("data-edge=").count(), 4);
        assert_eq!(svg.matches("data-node=").count(), 3);
    }
}

#[test]
fn unsupported_or_incomplete_is_never_a_partial_image() {
    for src in [
        "",
        "graph TD",
        "graph TD; A-->B; B-->",
        "flowchart XX; A",
        "flowchart LR\nsubgraph X\nA\nend",
        "graph LR; A[日]",
        "sequenceDiagram\nA->>B: hi",
        "graph LR; A[open",
        "graph TD; A\nclick A href \"https://example.org\"",
    ] {
        assert_eq!(render(src), None, "{src}");
    }
    assert_eq!(
        render(&format!("graph LR; A\n%%{}", " ".repeat(MAX_INPUT))),
        None
    );
}

#[test]
fn repeated_ids_keep_the_first_index_and_the_last_explicit_label() {
    let names = (0..70).map(|i| format!("n{i};")).collect::<String>();
    for prefix in [format!("A[Old];{names}"), format!("{names}A[Old];")] {
        let base = format!("graph TD;{prefix}");
        let original = render(&base).unwrap();
        let edited = render(&format!("{base}A[x];")).unwrap();
        assert_ne!(edited, original);
        assert_eq!(
            render(&format!("{base}{}", "A;".repeat(8000))),
            Some(original)
        );
        assert_eq!(
            render(&format!("{base}{}A;", "A[x];".repeat(3000))),
            Some(edited)
        );
    }
}

#[test]
fn parser_and_writer_are_bounded_on_a_small_worker_stack() {
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let header = "graph TD; A\n%%";
            let full = format!("{header}{}", " ".repeat(MAX_INPUT - header.len()));
            assert_eq!(render(&full).unwrap(), render("graph TD; A").unwrap());
            assert!(render(&format!("{full} ")).is_none());

            // A single output byte more must not yield a truncated image.
            let text = "&".repeat(12_936);
            let exact = render(&format!("graph LR; A[\"{text}\"]")).unwrap();
            assert_eq!(exact.len(), 65_536);
            assert!(render(&format!("graph LR; A[\"{text}Z\"]")).is_none());
            assert!(render(include_str!("fixtures/chat.mmd")).is_some());
        })
        .unwrap()
        .join()
        .unwrap();
}

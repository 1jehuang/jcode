#[test]
fn test_mermaid_block_detection() {
    // Without a native image protocol, Mermaid fences stay useful as readable
    // source code instead of becoming a half-block image or a text stub.
    let md = "```mermaid\nflowchart LR\n    A --> B\n```";
    let lines = with_mermaid_rendering_override(Some(true), || {
        mermaid::with_herdr_webui_override(Some(false), || {
            mermaid::with_image_protocol_override(Some(false), || render_markdown(md))
        })
    });
    let text: String = lines
        .iter()
        .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
        .collect();

    assert!(
        text.contains("mermaid"),
        "Expected code block header: {text}"
    );
    assert!(
        text.contains("flowchart LR"),
        "Expected raw Mermaid source: {text}"
    );
    assert!(
        lines.iter().all(|line| {
            mermaid::parse_image_placeholder(line).is_none()
                && mermaid::parse_inline_image_placeholder(line).is_none()
        }),
        "Unsupported terminals must not receive a Mermaid image placeholder: {text}"
    );
}

#[cfg(feature = "mermaid-renderer")]
#[test]
fn lazy_mermaid_without_native_protocol_also_renders_source() {
    let md = "```mermaid\nflowchart TD\n    Start --> Finish\n```";
    let lines = with_mermaid_rendering_override(Some(true), || {
        mermaid::with_herdr_webui_override(Some(false), || {
            mermaid::with_image_protocol_override(Some(false), || {
                render_markdown_lazy(md, Some(80), 0..usize::MAX)
            })
        })
    });
    let text = lines_to_string(&lines);

    assert!(text.contains("┌─ mermaid"), "missing source header: {text}");
    assert!(text.contains("Start --> Finish"), "missing source: {text}");
    assert!(lines.iter().all(|line| {
        mermaid::parse_image_placeholder(line).is_none()
            && mermaid::parse_inline_image_placeholder(line).is_none()
    }));
}

#[test]
fn streaming_mermaid_without_native_protocol_keeps_source_visible() {
    let md = "```mermaid\nflowchart TD\n    Stream --> Source\n```";
    let lines = with_mermaid_rendering_override(Some(true), || {
        mermaid::with_herdr_webui_override(Some(false), || {
            mermaid::with_image_protocol_override(Some(false), || {
                with_streaming_render_context(|| render_markdown_with_width(md, Some(80)))
            })
        })
    });
    let text = lines_to_string(&lines);

    assert!(text.contains("┌─ mermaid"), "missing source header: {text}");
    assert!(text.contains("Stream --> Source"), "missing source: {text}");
    assert!(!text.contains("rendering mermaid diagram"), "{text}");
    assert!(lines.iter().all(|line| {
        mermaid::parse_image_placeholder(line).is_none()
            && mermaid::parse_inline_image_placeholder(line).is_none()
    }));
}

#[cfg(feature = "mermaid-renderer")]
#[test]
fn mermaid_gate_accepts_native_protocol_and_rejects_halfblock_fallback() {
    with_mermaid_rendering_override(Some(true), || {
        mermaid::with_herdr_webui_override(Some(false), || {
            mermaid::with_image_protocol_override(Some(false), || {
                assert!(!should_render_mermaid_block(Some("mermaid")));
            })
        });
        mermaid::with_herdr_webui_override(Some(false), || {
            mermaid::with_image_protocol_override(Some(true), || {
                assert!(should_render_mermaid_block(Some("mermaid")));
            })
        });
        // The webui pane is the exception: Halfblocks text art there is
        // exactly what the browser terminal can draw.
        mermaid::with_herdr_webui_override(Some(true), || {
            mermaid::with_image_protocol_override(Some(false), || {
                assert!(should_render_mermaid_block(Some("mermaid")));
            })
        });
    });
}

#[cfg(feature = "mermaid-renderer")]
#[test]
fn rejected_mermaid_preserves_copyable_source_in_full_and_lazy_markdown() {
    mermaid::with_image_protocol_override(Some(true), || {
        for source in [
            "sequenceDiagram\n    Alice->>Bob: Hello",
            "graph LR\n    A[開始] --> B[完了]",
            "flowchart TD\n    A -->",
        ] {
            let md = format!("Before\n\n```mermaid\n{source}\n```\n\nAfter");
            let render = || {
                (
                    render_markdown_with_width(&md, Some(80)),
                    render_markdown_lazy(&md, Some(80), 0..80),
                    render_markdown_lazy(&md, Some(80), 80..160),
                )
            };
            let disabled = with_mermaid_rendering_override(Some(false), render);
            let rejected = with_mermaid_rendering_override(Some(true), render);
            assert_eq!(rejected, disabled, "source fallback for {source:?}");

            let (full, visible, offscreen) = rejected;
            for lines in [full, visible] {
                let targets = extract_copy_targets_from_rendered_lines(&lines);
                assert_eq!(targets.len(), 1);
                assert_eq!(
                    targets[0].kind,
                    CopyTargetKind::CodeBlock {
                        language: Some("mermaid".into()),
                    }
                );
                assert_eq!(targets[0].content, source);
            }
            assert!(lines_to_string(&offscreen).contains("[mermaid block: 2 lines]"));
        }
    });
}

#[cfg(feature = "mermaid-renderer")]
#[test]
fn supported_mermaid_graph_keeps_image_output_in_full_and_lazy_markdown() {
    let source = "graph LR\n    Input --> Output\n";
    let md = format!("```mermaid\n{source}```");
    with_mermaid_rendering_override(Some(true), || {
        mermaid::with_image_protocol_override(Some(true), || {
            let result = mermaid::render_mermaid_untracked(source, None);
            assert!(matches!(result, mermaid::RenderResult::Image { .. }));
            // With no real picker the renderer emits a size label instead of an
            // inline marker. Preserve its output in either environment.
            let expected = mermaid::result_to_lines(result, None);
            assert_eq!(render_markdown(&md), expected);
            assert_eq!(render_markdown_lazy(&md, None, 0..80), expected);
        });
    });
}

#[test]
fn test_mixed_code_and_mermaid() {
    // Mixed content should render both correctly
    let md = "```rust\nfn main() {}\n```\n\n```mermaid\nflowchart TD\n    A\n```\n\n```python\nprint('hi')\n```";
    let lines = render_markdown(md);

    // Should have output for all blocks
    assert!(
        lines.len() >= 3,
        "Expected multiple lines for mixed content"
    );
}

#[cfg(feature = "mermaid-renderer")]
#[test]
fn test_mermaid_renders_inline_even_in_pinned_diagram_mode() {
    // Regression: pinned/margin diagram modes must not replace the inline
    // diagram with a "see sidebar" text stub. The transcript always renders
    // the diagram (or its placeholder) inline; pinned mode only *adds* the
    // dedicated pane.
    let md = "```mermaid\nflowchart LR\n    A --> B\n```";
    set_diagram_mode_override(Some(DiagramDisplayMode::Pinned));
    let lines = render_markdown(md);
    set_diagram_mode_override(None);
    let text = lines_to_string(&lines);

    assert!(
        !text.contains("sidebar"),
        "Pinned mode must not emit a sidebar-only stub in the transcript: {text}"
    );
}

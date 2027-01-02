//! Tool message rendering.

use super::*;

#[cfg(test)]
pub(crate) fn render_tool_message(
    msg: &DisplayMessage,
    width: u16,
    diff_mode: crate::config::DiffDisplayMode,
) -> Vec<Line<'static>> {
    render_tool_message_with_status(
        msg,
        width,
        diff_mode,
        &tools_ui::ToolStatus::new(msg.tool_data.as_ref(), &msg.content),
    )
}

pub(crate) fn render_tool_message_with_status(
    msg: &DisplayMessage,
    width: u16,
    diff_mode: crate::config::DiffDisplayMode,
    status: &tools_ui::ToolStatus<'_>,
) -> Vec<Line<'static>> {
    let output_failed = status.failed();
    if !output_failed && let Some(lines) = render_scheduled_tool_message(msg, width) {
        return lines;
    }

    let centered = markdown::center_code_blocks();

    // A restored or remotely mirrored transcript can occasionally retain the
    // todo result while losing its paired ToolCall metadata. Recognize the
    // structured todo payload itself so the full card never disappears merely
    // because that display-only association was unavailable.
    let is_todo_tool = msg
        .tool_data
        .as_ref()
        .is_none_or(|tc| tools_ui::canonical_tool_name(&tc.name) == "todo");
    if is_todo_tool
        && !output_failed
        && let Some(parsed) = parse_todo_tool_output(&msg.content)
    {
        if !parsed.goal_updates.is_empty() || parsed.plan_update.is_some() {
            return render_todo_assessment_updates(
                parsed.plan_update.as_ref(),
                &parsed.goal_updates,
                width,
            );
        }
        // An empty todo read (the model probing the list before planning) has
        // nothing to show. Rendering the "No tasks yet" placeholder card there
        // just adds transcript noise, so collapse it to a compact line.
        if parsed.todos.is_empty() && parsed.goals.is_empty() {
            return vec![Line::from(vec![
                Span::raw("  "),
                Span::styled("todo", Style::default().fg(todo_meta_color())),
                Span::styled("  no tasks", Style::default().fg(dim_color())),
            ])];
        }
        let payload = serde_json::json!({
            "todos": parsed.todos,
            "plan": parsed.plan,
            "goals": parsed.goals,
        })
        .to_string();
        return render_todos_message(
            &DisplayMessage::todos(payload),
            width,
            crate::config::DiffDisplayMode::Off,
        );
    }

    let mut lines: Vec<Line<'static>> = Vec::new();
    // A restored error is still actionable even if its ToolCall was lost.
    // Give it a real row (and copy target) without inventing any arguments.
    let fallback;
    let tc = match &msg.tool_data {
        Some(tc) => tc,
        None if output_failed || status.counts.is_some() => {
            fallback = ToolCall {
                name: "tool".into(),
                ..Default::default()
            };
            &fallback
        }
        None => return lines,
    };

    let token_badge = tool_output_token_badge(&msg.content);
    let usage_label =
        || tools_ui::tool_usage_label(&token_badge.label, msg.duration_secs, &msg.content);

    if tools_ui::is_memory_store_tool(tc) && !output_failed {
        let content = tc
            .input
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let category = tc
            .input
            .get("category")
            .and_then(|v| v.as_str())
            .or_else(|| tc.input.get("tag").and_then(|v| v.as_str()))
            .unwrap_or("fact");
        let title = format!("🧠 saved ({}) · {}", category, usage_label());
        let border_style = Style::default().fg(rgb(255, 200, 100));
        let text_style = Style::default().fg(dim_color());
        let max_box = (width.saturating_sub(4) as usize).min(72);
        let inner_width = max_box.saturating_sub(4);

        let mut box_content: Vec<Line<'static>> = Vec::new();
        let text_display_width = unicode_width::UnicodeWidthStr::width(content);
        if text_display_width <= inner_width {
            box_content.push(Line::from(Span::styled(content.to_string(), text_style)));
        } else {
            for chunk in split_by_display_width(content, inner_width) {
                box_content.push(Line::from(Span::styled(chunk, text_style)));
            }
        }

        let box_lines = render_rounded_box(&title, box_content, max_box, border_style);
        for line in box_lines {
            lines.push(line);
        }
        if centered {
            left_pad_lines_for_centered_mode(&mut lines, width);
        }
        return lines;
    }

    if tools_ui::is_memory_recall_tool(tc) && !output_failed {
        let border_style = Style::default().fg(rgb(150, 180, 255));
        let text_style = Style::default().fg(dim_color());

        let mut entries: Vec<(String, String)> = Vec::new();
        for line in msg.content.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("- [")
                && let Some(rest) = trimmed.strip_prefix("- [")
                && let Some(bracket_end) = rest.find(']')
            {
                let cat = rest[..bracket_end].to_string();
                let content = rest[bracket_end + 1..].trim();
                let content = if let Some(tag_start) = content.rfind(" [") {
                    content[..tag_start].trim()
                } else {
                    content
                };
                entries.push((cat, content.to_string()));
            }
        }

        if !entries.is_empty() {
            let count = entries.len();
            let tiles = group_into_tiles(entries);
            let header_text = format!(
                "🧠 recalled {} memor{} · {}",
                count,
                if count == 1 { "y" } else { "ies" },
                usage_label()
            );
            let header = Line::from(Span::styled(header_text, border_style));
            let total_width = (width.saturating_sub(4) as usize).min(120);
            let tile_lines =
                render_memory_tiles(&tiles, total_width, border_style, text_style, Some(header));
            for line in tile_lines {
                lines.push(line);
            }
            if centered {
                left_pad_lines_for_centered_mode(&mut lines, width);
            }
            return lines;
        }
    }

    let batch_counts = status.counts;
    let is_partial_batch = output_failed && batch_counts.is_some_and(|counts| counts.succeeded > 0);
    let is_error = output_failed && !is_partial_batch;

    let (icon, icon_color) = if is_partial_batch {
        ("⚠", rgb(214, 184, 92))
    } else if is_error {
        ("✗", rgb(220, 100, 100))
    } else if status.children.iter().any(|child| child.missing_status()) {
        ("?", dim_color())
    } else {
        ("✓", rgb(100, 180, 100))
    };

    let is_edit_tool = tools_ui::is_edit_tool_name(&tc.name);
    let (additions, deletions) = if is_edit_tool {
        diff_change_counts_for_tool(tc, &msg.content)
    } else {
        (0, 0)
    };
    let has_diff_changes = additions > 0 || deletions > 0;
    let has_inline_diff = is_edit_tool
        && diff_mode.is_inline()
        && (has_diff_changes || !is_error)
        && edit_tool_has_inline_diff(tc, &msg.content);
    let show_header_diff_counts = has_diff_changes && !has_inline_diff;

    let block_width = if centered {
        super::super::centered_content_block_width(width, 96)
    } else {
        width as usize
    };
    let row_width = block_width.saturating_sub(1);
    let token_suffix = tools_ui::tool_usage_suffix(
        token_badge.label,
        token_badge.color,
        msg.duration_secs,
        &msg.content,
    );
    let display_name = if batch_counts.is_some() {
        "batch".to_string()
    } else {
        tools_ui::resolve_display_tool_name(&tc.name).to_string()
    };
    let intent = tc
        .intent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    // The default compact row shows just the intent. Do not measure and
    // format a command, path or arguments only to discard them. The inline
    // diff also carries the path unless the edit failed.
    let show_summary = (intent.is_none() || is_partial_batch || tools_ui::show_tool_call_details())
        && (!has_inline_diff || is_error);
    let summary = if !show_summary {
        String::new()
    } else if let Some(counts) = batch_counts {
        if counts.failed > 0 {
            if counts.succeeded == 0 {
                format!("{}/{} failed", counts.failed, counts.total())
            } else {
                format!("{}/{} succeeded", counts.succeeded, counts.total())
            }
        } else if counts.total() == 1 {
            "1 call".to_string()
        } else {
            format!("{} calls", counts.total())
        }
    } else {
        let base_prefix = format!("  {} {} ", icon, display_name);
        let edit_suffix_width = if show_header_diff_counts {
            UnicodeWidthStr::width(format!(" (+{} -{})", additions, deletions).as_str())
        } else {
            0
        };
        let reserved_summary_width = row_width
            .saturating_sub(UnicodeWidthStr::width(base_prefix.as_str()))
            .saturating_sub(token_suffix.width())
            .saturating_sub(edit_suffix_width);
        let intent_reserved_width = intent
            .map(|intent| UnicodeWidthStr::width(intent).saturating_add(3))
            .unwrap_or(0)
            .min(reserved_summary_width.saturating_sub(8));
        let technical_summary_width = reserved_summary_width.saturating_sub(intent_reserved_width);

        if tc.name == "subagent"
            && let Some(title) = msg
                .title
                .as_deref()
                .filter(|title| !title.trim().is_empty())
        {
            super::super::line_plain_text(&super::super::truncate_line_with_ellipsis_to_width(
                &Line::from(title.to_string()),
                technical_summary_width,
            ))
        } else {
            tools_ui::get_tool_summary_with_budget(tc, 50, Some(technical_summary_width))
        }
    };

    let mut tool_line = vec![
        Span::styled(format!("  {} ", icon), Style::default().fg(icon_color)),
        Span::styled(display_name, Style::default().fg(tool_color())),
    ];
    if let Some(intent) = intent {
        tool_line.push(Span::styled(" · ", Style::default().fg(dim_color())));
        tool_line.push(Span::styled(
            intent.to_string(),
            Style::default().fg(tool_color()),
        ));
        if !summary.is_empty() && summary != intent {
            tool_line.push(Span::styled(" · ", Style::default().fg(dim_color())));
            tool_line.push(Span::styled(summary, Style::default().fg(dim_color())));
        }
    } else if !summary.is_empty() {
        tool_line.push(Span::styled(
            format!(" {}", summary),
            Style::default().fg(dim_color()),
        ));
    }
    if show_header_diff_counts {
        tool_line.push(Span::styled(" (", Style::default().fg(dim_color())));
        tool_line.push(Span::styled(
            format!("+{}", additions),
            Style::default().fg(diff_add_color()),
        ));
        tool_line.push(Span::styled(" ", Style::default().fg(dim_color())));
        tool_line.push(Span::styled(
            format!("-{}", deletions),
            Style::default().fg(diff_del_color()),
        ));
        tool_line.push(Span::styled(")", Style::default().fg(dim_color())));
    }
    let rendered_tool_line =
        tools_ui::tool_header(&Line::from(tool_line), &token_suffix, row_width);
    lines.push(rendered_tool_line);
    // This is the requested speech, not confirmation that the player ran.
    if tools_ui::canonical_tool_name(&tc.name) == "speak"
        && let Some(text) = tc.input.get("text").and_then(|v| v.as_str())
        && row_width > 2
    {
        let plain = crate::message::strip_ansi_escape_sequences(text);
        for paragraph in plain.lines() {
            let clean: String = paragraph.chars().filter(|c| !c.is_control() && !matches!(c, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')).collect();
            for mut row in markdown::wrap_line(Line::from(clean), row_width as usize - 2) {
                row.spans
                    .insert(0, Span::styled("│ ", Style::default().fg(dim_color())));
                lines.push(row);
            }
        }
    }
    if let Some(reason) = status.failure.as_deref() {
        lines.push(compact_failure_line(reason, row_width, 2));
        // A partial batch has both an outer warning and usable child receipts.
        if status.children.is_empty() {
            if centered {
                super::super::left_pad_lines_to_block_width(&mut lines, width, block_width);
            }
            return lines;
        }
    }
    if let Some(draft_lines) = render_gmail_draft_card(tc, &msg.content, is_error, row_width) {
        lines.extend(draft_lines);
    }

    // Optionally render the full agentgrep search output inline in the
    // transcript. Gated behind `display.show_agentgrep_output` (default false)
    // so most users keep the compact one-line summary.
    if tools_ui::canonical_tool_name(&tc.name) == "agentgrep"
        && crate::config::config().display.show_agentgrep_output
        && !msg.content.trim().is_empty()
    {
        for line in render_agentgrep_output_body(&msg.content, row_width) {
            lines.push(line);
        }
    }

    // Fallback command preview on a second line only when the row has no
    // intent. With an intent present, the command summary is inline-only: it
    // shows on the tool row when it fits and is dropped otherwise, never
    // spilling onto a second line.
    if tools_ui::canonical_tool_name(&tc.name) == "bash"
        && intent.is_none()
        && !lines[0].spans.iter().any(|span| span.content.contains('$'))
        && let Some(command) = tc.input.get("command").and_then(|v| v.as_str())
    {
        let detail_width = row_width.saturating_sub(4).max(1);
        let command_detail = tools_ui::get_tool_summary_with_budget(tc, 80, Some(detail_width));
        if !command_detail.trim().is_empty() {
            let detail_line = Line::from(vec![
                Span::raw("    "),
                Span::styled(command_detail, Style::default().fg(dim_color())),
            ]);
            lines.push(super::super::truncate_line_with_ellipsis_to_width(
                &detail_line,
                row_width,
            ));
        } else if !command.trim().is_empty() {
            let fallback = format!("$ {}", command.trim());
            let detail_line = Line::from(vec![
                Span::raw("    "),
                Span::styled(fallback, Style::default().fg(dim_color())),
            ]);
            lines.push(super::super::truncate_line_with_ellipsis_to_width(
                &detail_line,
                row_width,
            ));
        }
    }

    if tools_ui::canonical_tool_name(&tc.name) == "bash"
        && tools_ui::show_bash_output()
        && msg.content.trim() != "Command completed successfully (no output)"
    {
        const MAX_COLLAPSED_OUTPUT_LINES: usize = 3;
        let output_lines = msg.content.lines().filter(|line| !line.trim().is_empty());
        let total = output_lines.clone().count();
        for output in output_lines.skip(total.saturating_sub(MAX_COLLAPSED_OUTPUT_LINES)) {
            let output_line = Line::from(vec![
                Span::raw("      "),
                Span::styled(output.to_string(), Style::default().fg(dim_color())),
            ]);
            lines.push(super::super::truncate_line_with_ellipsis_to_width(
                &output_line,
                row_width,
            ));
        }
    }

    if !status.children.is_empty() {
        let all_failed = batch_counts.is_some_and(|counts| {
            counts.failed > 0 && counts.succeeded == 0 && counts.total() == status.children.len()
        });
        for child in &status.children {
            let params = tools_ui::batch_subcall_params(child.input);
            let intent = tools_ui::batch_subcall_intent(child.input, &params);

            let sub_tc = ToolCall {
                id: String::new(),
                name: tools_ui::resolve_display_tool_name(child.name).to_string(),
                input: params,
                intent,
                thought_signature: None,
            };

            let sub_result = child.output;
            let failure = child.failure.as_deref();
            let sub_errored = failure.is_some() || all_failed;
            let (sub_icon, sub_icon_color) = if sub_errored {
                ("✗", rgb(220, 100, 100))
            } else if child.missing_status() {
                ("?", dim_color())
            } else {
                ("✓", rgb(100, 180, 100))
            };

            lines.push(tools_ui::render_batch_subcall_line(
                &sub_tc,
                sub_icon,
                sub_icon_color,
                50,
                Some(row_width),
                sub_result,
            ));

            if sub_errored {
                lines.push(compact_failure_line(
                    failure.unwrap_or("Batch did not return a diagnostic for this call"),
                    row_width,
                    4,
                ));
                continue;
            }

            if let Some(result) = sub_result
                && let Some(mut draft_lines) = render_gmail_draft_card(
                    &sub_tc,
                    result,
                    sub_errored,
                    row_width.saturating_sub(4),
                )
            {
                for line in &mut draft_lines {
                    line.spans.insert(0, Span::raw("    "));
                }
                lines.extend(draft_lines);
            }

            if tools_ui::canonical_tool_name(&sub_tc.name) == "todo"
                && !sub_errored
                && let Some(result) = sub_result
                && let Some(parsed) = parse_todo_tool_output(result)
            {
                let nested_width = row_width.saturating_sub(4).max(1).min(u16::MAX as usize) as u16;
                let mut todo_lines =
                    if parsed.goal_updates.is_empty() && parsed.plan_update.is_none() {
                        let payload = serde_json::json!({
                            "todos": parsed.todos,
                            "plan": parsed.plan,
                            "goals": parsed.goals,
                        })
                        .to_string();
                        render_todos_message(
                            &DisplayMessage::todos(payload),
                            nested_width,
                            crate::config::DiffDisplayMode::Off,
                        )
                    } else {
                        render_todo_assessment_updates(
                            parsed.plan_update.as_ref(),
                            &parsed.goal_updates,
                            nested_width,
                        )
                    };
                for line in &mut todo_lines {
                    line.spans.insert(0, Span::raw("    "));
                }
                lines.extend(todo_lines);
            }
        }
    }

    if diff_mode.is_inline()
        && is_edit_tool
        && let Some(change_lines) = edit_tool_inline_diff_lines(tc, &msg.content)
    {
        let full_inline = diff_mode.is_full_inline();
        let file_path_for_ext = tc
            .input
            .get("file_path")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .or_else(|| {
                tc.input
                    .get("patch_text")
                    .and_then(|v| v.as_str())
                    .and_then(
                        |patch_text| match tools_ui::edit_render_name(&tc.name, &tc.input) {
                            "apply_patch" => tools_ui::extract_apply_patch_primary_file(patch_text),
                            "patch" => tools_ui::extract_unified_patch_primary_file(patch_text),
                            _ => None,
                        },
                    )
            });
        const MAX_DIFF_LINES: usize = MAX_INLINE_DIFF_LINES;
        let total_changes = change_lines.len();
        let additions = change_lines
            .iter()
            .filter(|line| line.kind == DiffLineKind::Add)
            .count();
        let deletions = change_lines
            .iter()
            .filter(|line| line.kind == DiffLineKind::Del)
            .count();

        let (display_lines, truncated, half_point): (Vec<&ParsedDiffLine>, bool, usize) =
            if full_inline || total_changes <= MAX_DIFF_LINES {
                (change_lines.iter().collect(), false, usize::MAX)
            } else {
                let half = MAX_DIFF_LINES / 2;
                let mut result: Vec<&ParsedDiffLine> = change_lines.iter().take(half).collect();
                result.extend(change_lines.iter().skip(total_changes - half));
                (result, true, half)
            };

        let pad_str = "";

        let diff_file_path =
            |line: &ParsedDiffLine| line.file_path.clone().or_else(|| file_path_for_ext.clone());
        let first_file_path = display_lines.first().and_then(|line| diff_file_path(line));
        lines.push(inline_diff_header(
            "╭─",
            Some((additions, deletions)),
            first_file_path.as_deref(),
            row_width,
        ));

        let mut shown_truncation = false;
        let mut previous_file_path = first_file_path;
        let number_width = change_lines
            .iter()
            .map(|line| line.prefix.trim().trim_end_matches(['+', '-']).len())
            .max()
            .unwrap_or(0);

        for (i, line) in display_lines.iter().enumerate() {
            if truncated && !shown_truncation && i >= half_point {
                let skipped = total_changes - MAX_DIFF_LINES;
                lines.push(
                    super::super::truncate_line_with_ellipsis_to_width(
                        &Line::from(Span::styled(
                            format!("{}│ ... {} more changes ...", pad_str, skipped),
                            Style::default().fg(dim_color()),
                        )),
                        row_width,
                    )
                    .alignment(ratatui::layout::Alignment::Left),
                );
                shown_truncation = true;
            }

            let current_file_path = diff_file_path(line);
            if i > 0 && current_file_path != previous_file_path {
                lines.push(inline_diff_header(
                    "├─",
                    None,
                    current_file_path.as_deref(),
                    row_width,
                ));
            }
            previous_file_path = current_file_path.clone();

            if full_inline {
                let file_ext = current_file_path
                    .as_deref()
                    .and_then(|p| std::path::Path::new(p).extension())
                    .and_then(|e| e.to_str());
                lines.extend(expanded_diff_row(line, file_ext, number_width, row_width));
                continue;
            }

            let base_color = if line.kind == DiffLineKind::Add {
                diff_add_color()
            } else {
                diff_del_color()
            };

            let border_prefix = format!("{}│ ", pad_str);
            let prefix_visual_width = unicode_width::UnicodeWidthStr::width(border_prefix.as_str())
                + unicode_width::UnicodeWidthStr::width(line.prefix.as_str());
            let max_content_width = row_width.saturating_sub(prefix_visual_width);

            let mut spans: Vec<Span<'static>> = vec![
                Span::styled(border_prefix, Style::default().fg(dim_color())),
                Span::styled(line.prefix.clone(), Style::default().fg(base_color)),
            ];

            if !line.content.is_empty() {
                let content = &line.content;
                let file_ext = current_file_path
                    .as_deref()
                    .and_then(|p| std::path::Path::new(p).extension())
                    .and_then(|e| e.to_str());
                let content_vis_width = unicode_width::UnicodeWidthStr::width(content.as_str());
                if !full_inline && max_content_width > 1 && content_vis_width > max_content_width {
                    let mut end = 0;
                    let mut vis_w = 0;
                    let limit = max_content_width.saturating_sub(1);
                    for (i, ch) in content.char_indices() {
                        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                        if vis_w + cw > limit {
                            break;
                        }
                        vis_w += cw;
                        end = i + ch.len_utf8();
                    }
                    let truncated = &content[..end];
                    let highlighted = markdown::highlight_line(truncated, file_ext);
                    for span in highlighted {
                        spans.push(tint_span_with_diff_color(span, base_color));
                    }
                    spans.push(Span::styled("…", Style::default().fg(dim_color())));
                } else {
                    let highlighted = markdown::highlight_line(content.as_str(), file_ext);
                    for span in highlighted {
                        spans.push(tint_span_with_diff_color(span, base_color));
                    }
                }
            }

            lines.push(Line::from(spans).alignment(ratatui::layout::Alignment::Left));
        }

        let footer = format!("{pad_str}╰─");
        lines.push(
            super::super::truncate_line_with_ellipsis_to_width(
                &Line::from(Span::styled(footer, Style::default().fg(dim_color()))),
                width as usize,
            )
            .alignment(ratatui::layout::Alignment::Left),
        );
    }

    if centered {
        super::super::left_pad_lines_to_block_width(&mut lines, width, block_width);
    }

    lines
}

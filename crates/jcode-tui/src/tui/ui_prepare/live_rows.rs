//! Refresh the two live parts of an otherwise cached transcript. A swarm
//! update can affect any spawn tool (including a unique-label fallback), but
//! never an ordinary tool result. A response timer affects only the footer.
use super::*;

pub(super) fn refresh(
    app: &dyn TuiState,
    key: &BodyCacheKey,
    base: BodyCacheEntry,
) -> (Arc<PreparedMessages>, &'static str) {
    let messages = app.display_messages();
    let mut body = base.prepared;
    // The low version bit encodes pinned-todo visibility. Keep the full path
    // for layout changes, incomplete tracking, or pending deferred diagrams.
    if base.key.messages_version % 2 != key.messages_version % 2
        || body.message_boundaries.len() != base.msg_count
        || body.mermaid_pending_epoch.is_some()
        || base.prompt_offset != app.compacted_hidden_user_prompts()
        || base.prompt_color_count
            != app.display_user_message_count() + input_ui::pending_prompt_count(app)
    {
        return (Arc::new(prepare_body(app, key.width, false)), "full");
    }

    // On a pure live update the version already proves the message content
    // unchanged. Otherwise use the normal hash and collapsed-DM checks. Never
    // splice a stale suffix containing a second, unchecked live card.
    let mut keep =
        if base.key.messages_version == key.messages_version && base.msg_count == messages.len() {
            base.msg_count
        } else {
            matching_prefix_len(&body, messages)
        };
    if base.key.last_response_age_label != key.last_response_age_label
        || (key.last_response_age_label.is_some() && base.msg_count != messages.len())
    {
        // An append makes the old footer non-final, a truncation may reveal a
        // new one. Rebuild both possible positions with the ordinary renderer.
        keep = keep.min(base.msg_count.min(messages.len()).saturating_sub(1));
    }
    if base.key.swarm_members_signature != key.swarm_members_signature {
        let ctx = BodyRenderCtx::live(app, key.width);
        markdown::set_center_code_blocks(ctx.centered);
        for (index, msg) in messages[..keep].iter().enumerate() {
            let Some(tool) = &msg.tool_data else { continue };
            if tools_ui::canonical_tool_name(&tool.name) != "swarm" || msg.role != "tool" {
                continue;
            }
            // Anchors and card insertion/removal can move subsequent rows.
            // Let the existing tail builder regenerate all affected indexes.
            if ctx.anchored_images.by_tool.contains_key(&tool.id)
                || !refresh_tool(&mut body, &ctx, msg, index)
            {
                keep = index;
                break;
            }
        }
    }
    if keep < base.msg_count {
        truncate_prepared_to_boundary(Arc::make_mut(&mut body), keep);
    }
    super::super::note_body_incremental_reuse(keep);
    (
        prepare_body_incremental(app, key.width, body, keep),
        "live_rows",
    )
}

/// Use the canonical renderer, including truncation and copy mapping. A spawn
/// card follows the tool's copy target and has no targets or edits of its own.
/// Only replace it when the entire tool retains the same row and raw extents.
fn refresh_tool(
    body: &mut Arc<PreparedMessages>,
    ctx: &BodyRenderCtx<'_>,
    msg: &DisplayMessage,
    index: usize,
) -> bool {
    let (start, raw_start) = index.checked_sub(1).map_or((0, 0), |i| {
        let b = body.message_boundaries[i];
        (b.wrapped_len, b.raw_len)
    });
    let end = body.message_boundaries[index];
    let mut acc = BodyAcc {
        body_has_content: start != 0,
        ..BodyAcc::default()
    };
    render_message_into(ctx, &mut acc, msg, index);
    let next = acc.wrap(ctx.width);
    if start + next.wrapped_lines.len() != end.wrapped_len
        || raw_start + next.raw_plain_lines.len() != end.raw_len
        || !next.image_regions.is_empty()
    {
        return false;
    }
    let rows = start..end.wrapped_len;
    if body.wrapped_lines[rows.clone()] == next.wrapped_lines {
        return true;
    }
    let body = Arc::make_mut(body);
    body.wrapped_lines[rows.clone()].clone_from_slice(&next.wrapped_lines);
    Arc::make_mut(&mut body.wrapped_plain_lines)[rows.clone()]
        .clone_from_slice(&next.wrapped_plain_lines);
    Arc::make_mut(&mut body.wrapped_copy_offsets)[rows.clone()]
        .copy_from_slice(&next.wrapped_copy_offsets);
    Arc::make_mut(&mut body.raw_plain_lines)[raw_start..end.raw_len]
        .clone_from_slice(&next.raw_plain_lines);
    for (dst, src) in Arc::make_mut(&mut body.wrapped_line_map)[rows]
        .iter_mut()
        .zip(next.wrapped_line_map.iter())
    {
        *dst = WrappedLineMap {
            raw_line: raw_start + src.raw_line,
            ..*src
        };
    }
    true
}

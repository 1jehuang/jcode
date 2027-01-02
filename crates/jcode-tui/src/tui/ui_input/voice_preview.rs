use super::*;

pub(super) fn voice_ghost(
    preview: Option<&crate::tui::VoiceComposerPreview>,
) -> Option<(&str, Style)> {
    let preview = preview?;
    let color = if preview.recording {
        rgb(200, 200, 210)
    } else {
        rgb(140, 200, 255)
    };
    Some((
        preview.live.as_str(),
        Style::default().fg(dim_color_of(color)).italic(),
    ))
}

/// The input followed by the live voice transcript, exactly as it is drawn.
pub(super) fn input_with_ghost<'a>(
    input: &'a str,
    ghost: Option<&str>,
) -> std::borrow::Cow<'a, str> {
    match ghost.filter(|text| !text.is_empty()) {
        Some(text) if input.is_empty() || input.ends_with(char::is_whitespace) => {
            format!("{input}{text}").into()
        }
        Some(text) => format!("{input} {text}").into(),
        None => input.into(),
    }
}

fn dim_color_of(color: Color) -> Color {
    match color {
        Color::Rgb(r, g, b) => rgb(
            (r as u16 * 3 / 4) as u8,
            (g as u16 * 3 / 4) as u8,
            (b as u16 * 3 / 4) as u8,
        ),
        other => other,
    }
}

/// Truncate to `width` terminal cells, ending in `…` when cut.
pub(super) fn truncate_cells(text: &str, width: usize) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    if text.width() <= width {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let w = ch.width().unwrap_or(0);
        if used + w + 1 > width {
            break;
        }
        used += w;
        out.push(ch);
    }
    if width > 0 {
        out.push('…');
    }
    out
}

/// Noise floor below which microphone RMS is treated as silence.
const VOICE_NOISE_FLOOR: f32 = 0.002;
/// Minimum peak reference so quiet background noise is never amplified to full scale.
const VOICE_MIN_PEAK: f32 = 0.03;

/// Normalize an RMS level to a 0..=1 bar height relative to the window's peak,
/// so both quiet laptop mics and loud mics use the full vertical range while
/// true silence stays flat.
fn voice_level_height(level: f32, peak: f32) -> f32 {
    if level <= VOICE_NOISE_FLOOR {
        return 0.0;
    }
    let span = (peak.max(VOICE_MIN_PEAK) - VOICE_NOISE_FLOOR).max(f32::EPSILON);
    ((level - VOICE_NOISE_FLOOR) / span)
        .clamp(0.0, 1.0)
        .powf(0.55)
}

/// Pack two adjacent normalized heights (0..=1) into one 2x4 Braille cell,
/// bottom-aligned so each column renders 1..=4 dots. `left` may be `None` for
/// the leading half-cell when the sample count is odd, keeping the newest
/// sample anchored in the right column of the final cell.
fn braille_pair(left: Option<f32>, right: f32) -> char {
    const LEFT_COL: [u32; 4] = [0x40, 0x44, 0x46, 0x47];
    const RIGHT_COL: [u32; 4] = [0x80, 0xA0, 0xB0, 0xB8];
    let left_bits = left
        .map(|h| LEFT_COL[(h.clamp(0.0, 1.0) * 3.0).round() as usize])
        .unwrap_or(0);
    let right_bits = RIGHT_COL[(right.clamp(0.0, 1.0) * 3.0).round() as usize];
    char::from_u32(0x2800 | left_bits | right_bits).unwrap_or('⣀')
}

/// Header row above the composer while voice input is active:
/// `● 0:07 ⣀⣠⣴⣾⣷⣦⣄… · Ctrl+Space send · Esc cancel`. Each Braille cell
/// packs two time samples (2x horizontal resolution), newest on the right,
/// colored by loudness. Never wraps: the hint is dropped first, then the
/// waveform shrinks.
pub(super) fn voice_waveform_line(
    preview: &crate::tui::VoiceComposerPreview,
    width: usize,
) -> Line<'static> {
    use unicode_width::UnicodeWidthStr;
    let mut spans: Vec<Span<'static>> = Vec::new();
    if !preview.recording {
        let dots = ["◌", "◍", "●", "◍"];
        let phase = (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() / 250)
            .unwrap_or(0)
            % dots.len() as u128) as usize;
        let mut text = format!("  {} Transcribing…", dots[phase]);
        if !preview.hint.is_empty() {
            text.push_str(" · ");
            text.push_str(&preview.hint);
        }
        let text = truncate_cells(&text, width);
        spans.push(Span::styled(
            text,
            Style::default().fg(rgb(140, 200, 255)).bold(),
        ));
        return Line::from(spans);
    }
    let label = format!(
        "  ● {}:{:02} ",
        preview.elapsed_secs / 60,
        preview.elapsed_secs % 60
    );
    let hint = if preview.hint.is_empty() {
        String::new()
    } else {
        format!("  {}", preview.hint)
    };
    let label_w = label.width();
    let mut hint_w = hint.width();
    if label_w + hint_w + 8 > width {
        hint_w = 0;
    }
    let wave_w = width.saturating_sub(label_w + hint_w).min(48);
    spans.push(Span::styled(
        truncate_cells(&label, width),
        Style::default().fg(rgb(255, 110, 110)).bold(),
    ));
    if wave_w > 0 {
        let levels = &preview.levels;
        let max_samples = wave_w * 2;
        let start = levels.len().saturating_sub(max_samples);
        let visible = &levels[start..];
        let cells = visible.len().div_ceil(2);
        let pad = wave_w.saturating_sub(cells);
        if pad > 0 {
            spans.push(Span::styled(
                "·".repeat(pad),
                Style::default().fg(rgb(70, 70, 80)),
            ));
        }
        let peak = visible.iter().copied().fold(VOICE_MIN_PEAK, f32::max);
        let mut i = 0;
        if visible.len() % 2 == 1 {
            let h = voice_level_height(visible[0], peak);
            let glyph = braille_pair(None, h);
            let color = rgb(
                (110.0 + 145.0 * h) as u8,
                (150.0 - 40.0 * h) as u8,
                (190.0 - 80.0 * h) as u8,
            );
            spans.push(Span::styled(glyph.to_string(), Style::default().fg(color)));
            i = 1;
        }
        while i + 1 < visible.len() {
            let hl = voice_level_height(visible[i], peak);
            let hr = voice_level_height(visible[i + 1], peak);
            let glyph = braille_pair(Some(hl), hr);
            let h = hl.max(hr);
            // Quiet bars recede, loud bars glow warm.
            let color = rgb(
                (110.0 + 145.0 * h) as u8,
                (150.0 - 40.0 * h) as u8,
                (190.0 - 80.0 * h) as u8,
            );
            spans.push(Span::styled(glyph.to_string(), Style::default().fg(color)));
            i += 2;
        }
    }
    if hint_w > 0 {
        spans.push(Span::styled(hint, Style::default().fg(dim_color())));
    }
    Line::from(spans)
}

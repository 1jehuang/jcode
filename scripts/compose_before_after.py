#!/usr/bin/env python3
"""Compose a side-by-side Before / After PNG for Discord release announcements.

Accepts either two PNG images (--before / --after) or two plain/ANSI terminal
frame text files (--before-text / --after-text) captured from the previous and
new jcode binaries, and produces a crisp dark-themed comparison card.
"""

from __future__ import annotations

import argparse
import io
import json
import math
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unicodedata

try:
    from PIL import Image, ImageChops, ImageDraw, ImageFont
except ImportError as error:  # pragma: no cover - Pillow is installed in CI/dev
    raise SystemExit(f"Pillow is required for compose_before_after.py: {error}") from error

try:
    import cairo
    import gi

    gi.require_version("Pango", "1.0")
    gi.require_version("PangoCairo", "1.0")
    from gi.repository import Pango, PangoCairo

    HAS_PANGOCAIRO = True
except Exception:  # pragma: no cover - fallback to Pillow when PangoCairo is absent
    HAS_PANGOCAIRO = False


BG_COLOR = (15, 17, 23)
CARD_BG = (22, 26, 35)
CARD_BORDER = (45, 52, 68)
TITLE_COLOR = (238, 241, 248)
TEXT_COLOR = (205, 214, 244)
BEFORE_BADGE_BG = (68, 34, 38)
BEFORE_BADGE_FG = (248, 150, 150)
AFTER_BADGE_BG = (26, 62, 46)
AFTER_BADGE_FG = (120, 232, 168)

ANSI_ESCAPE_RE = re.compile(r"\x1b\[[0-9;?]*[ -/]*[@-~]")
SENSITIVE_PATTERNS: tuple[tuple[re.Pattern[str], str], ...] = (
    # Full or truncated emails (e.g. jeremy@example.com or jeremy@…)
    (re.compile(r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]*[A-Za-z0-9….]*"), "user@example.com"),
    # Home directory paths (/home/<user>/... or /Users/<user>/...)
    (re.compile(r"/(?:home|Users)/[A-Za-z0-9._-]+"), "/home/user"),
    # Common API key / token prefixes
    (re.compile(r"\b(?:sk-[A-Za-z0-9_-]{8,}|gh[pousr]_[A-Za-z0-9]{8,}|AIza[A-Za-z0-9_-]{12,}|xox[baprs]-[A-Za-z0-9-]{8,}|AKIA[0-9A-Z]{12,})\b"), "[REDACTED]"),
)


def sanitize_text(text: str) -> str:
    """Redact emails, home paths, and API tokens while preserving column width where possible."""
    result = text
    for pattern, replacement in SENSITIVE_PATTERNS:
        result = pattern.sub(replacement, result)
    return result


def sanitize_cells_frame(data: dict) -> dict:
    """Return a copy of a `client:cells` frame with emails, home paths, and tokens redacted."""
    clean_rows = []
    for row in data.get("rows") or []:
        clean_row = []
        for run in row:
            if isinstance(run, list) and len(run) >= 4 and isinstance(run[0], str):
                orig = run[0]
                redacted = sanitize_text(orig)
                if len(redacted) < len(orig):
                    redacted = redacted + (" " * (len(orig) - len(redacted)))
                elif len(redacted) > len(orig):
                    redacted = redacted[: len(orig)]
                clean_row.append([redacted, run[1], run[2], run[3]])
            else:
                clean_row.append(run)
        clean_rows.append(clean_row)
    return {
        "width": data.get("width", 80),
        "height": data.get("height", len(clean_rows)),
        "rows": clean_rows,
    }
FONT_CANDIDATES = (
    "/usr/share/fonts/TTF/JetBrainsMonoNerdFontMono-Light.ttf",
    "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-Light.ttf",
    "/usr/share/fonts/TTF/JetBrainsMonoNerdFontMono-Regular.ttf",
    "/usr/share/fonts/TTF/JetBrainsMonoNLNerdFont-Regular.ttf",
    "/usr/share/fonts/noto/NotoSansMono-Regular.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf",
    "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
    "/System/Library/Fonts/Menlo.ttc",
)


def load_mono_font(size: int) -> ImageFont.FreeTypeFont | ImageFont.ImageFont:
    for candidate in FONT_CANDIDATES:
        if Path(candidate).is_file():
            try:
                return ImageFont.truetype(candidate, size=size)
            except OSError:
                continue
    return ImageFont.load_default()


def render_text_frame(
    text: str,
    *,
    font_size: int = 14,
    padding: int = 16,
    max_cols: int = 120,
    max_rows: int = 40,
) -> Image.Image:
    clean = ANSI_ESCAPE_RE.sub("", text).replace("\r\n", "\n").replace("\r", "\n")
    raw_lines = [line[:max_cols] for line in clean.splitlines()[:max_rows]] or [""]
    font = load_mono_font(font_size)
    bbox = font.getbbox("M")
    char_w = max(7, bbox[2] - bbox[0])
    line_h = max(font_size + 4, (bbox[3] - bbox[1]) + 6)
    cols = max(24, max(len(line) for line in raw_lines))
    width = cols * char_w + padding * 2
    height = len(raw_lines) * line_h + padding * 2
    img = Image.new("RGB", (width, height), CARD_BG)
    draw = ImageDraw.Draw(img)
    y = padding
    for line in raw_lines:
        draw.text((padding, y), line, fill=TEXT_COLOR, font=font)
        y += line_h
    return img


def crop_cells_rows(data: dict, spec: str | None) -> dict:
    """Slice a `client:cells` payload to a 0-based `start:end` row range."""
    if not spec:
        return data
    start_s, _, end_s = spec.partition(":")
    rows = data.get("rows") or []
    start = max(0, int(start_s)) if start_s.strip() else 0
    end = min(len(rows), int(end_s)) if end_s.strip() else len(rows)
    sliced = rows[start:end]
    return {
        "width": data.get("width", 80),
        "height": len(sliced),
        "rows": sliced,
    }


def load_kitty_config() -> dict:
    """Read font/color settings from ~/.config/kitty/kitty.conf when available."""
    conf: dict = {
        "font_family": "JetBrainsMono Nerd Font Light",
        "font_size": 11.0,
        "background": (0, 0, 0),
        "foreground": TEXT_COLOR,
    }
    kitty_conf = Path.home() / ".config" / "kitty" / "kitty.conf"
    if not kitty_conf.is_file():
        return conf
    try:
        lines = kitty_conf.read_text(encoding="utf-8", errors="ignore").splitlines()
    except OSError:
        return conf
    for raw in lines:
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split(None, 1)
        if len(parts) != 2:
            continue
        key, val = parts[0], parts[1].strip()
        if key == "font_family" and val:
            conf["font_family"] = val
        elif key == "font_size":
            try:
                size = float(val)
                if 6.0 <= size <= 72.0:
                    conf["font_size"] = size
            except ValueError:
                pass
        elif key in ("background", "foreground") and re.fullmatch(r"#[0-9a-fA-F]{6}", val):
            conf[key] = (int(val[1:3], 16), int(val[3:5], 16), int(val[5:7], 16))
    return conf


def _glyph_visual_cells(cluster: str) -> int:
    if not cluster:
        return 1
    ch = cluster[0]
    cp = ord(ch)
    if unicodedata.east_asian_width(ch) in ("W", "F"):
        return 2
    if 0x1F300 <= cp <= 0x1FAFF:
        return 2
    return 1


def _iter_cell_clusters(text: str):
    """Split a `client:cells` run into per-cell clusters (1 cell slot per base char)."""
    i = 0
    n = len(text)
    while i < n:
        cluster = text[i]
        i += 1
        while i < n and (
            unicodedata.combining(text[i]) or text[i] in ("\ufe0e", "\ufe0f", "\u200d")
        ):
            cluster += text[i]
            if text[i] == "\u200d" and i + 1 < n:
                i += 1
                cluster += text[i]
            i += 1
        yield cluster


def _render_cells_frame_pangocairo(
    data: dict,
    *,
    dpi: float = 192.0,
    pad_x: int = 16,
    pad_y: int = 14,
) -> Image.Image:
    """Render a `client:cells` frame via PangoCairo (FreeType + Fontconfig + HarfBuzz).

    Matches kitty's real Linux font stack, fontconfig emoji/Nerd Font fallback,
    metrics, and crisp vector box drawing completely headlessly.
    """
    kitty = load_kitty_config()
    width_cells = max(1, int(data.get("width", 80)))
    height_cells = max(1, int(data.get("height", 24)))
    rows = data.get("rows") or []

    font_family = kitty["font_family"]
    font_pt = float(kitty["font_size"])
    default_bg = kitty["background"]
    default_fg = kitty["foreground"]

    fo = cairo.FontOptions()
    fo.set_antialias(cairo.ANTIALIAS_GRAY)
    fo.set_hint_style(cairo.HINT_STYLE_SLIGHT)
    fo.set_hint_metrics(cairo.HINT_METRICS_ON)

    probe_surf = cairo.ImageSurface(cairo.FORMAT_ARGB32, 16, 16)
    probe_ctx = cairo.Context(probe_surf)
    probe_pctx = PangoCairo.create_context(probe_ctx)
    PangoCairo.context_set_resolution(probe_pctx, dpi)
    PangoCairo.context_set_font_options(probe_pctx, fo)

    base_desc = Pango.FontDescription.from_string(f"{font_family} {font_pt}")
    bold_desc = base_desc.copy()
    bold_desc.set_weight(Pango.Weight.BOLD)
    italic_desc = base_desc.copy()
    italic_desc.set_style(Pango.Style.ITALIC)

    probe_layout = Pango.Layout.new(probe_pctx)
    probe_layout.set_font_description(base_desc)
    probe_layout.set_text("MMMMMMMMMM", -1)
    _, logical = probe_layout.get_pixel_extents()
    cell_w = max(8, round(logical.width / 10.0))
    cell_h = max(12, logical.height)
    baseline = round(probe_layout.get_baseline() / Pango.SCALE)

    img_w = width_cells * cell_w + pad_x * 2
    img_h = height_cells * cell_h + pad_y * 2

    surf = cairo.ImageSurface(cairo.FORMAT_ARGB32, img_w, img_h)
    ctx = cairo.Context(surf)
    ctx.set_source_rgb(*(c / 255.0 for c in default_bg))
    ctx.paint()

    pctx = PangoCairo.create_context(ctx)
    PangoCairo.context_set_resolution(pctx, dpi)
    PangoCairo.context_set_font_options(pctx, fo)

    box_chars = set("─│╭╮╰╯┌┐└┘├┤┬┴┼▰▱")

    def draw_box_char(ch: str, x: float, y: float, w: float, h: float, rgb: tuple[float, float, float]) -> None:
        ctx.save()
        ctx.set_source_rgb(*rgb)
        lw = max(1.5, round(w * 0.10, 1))
        ctx.set_line_width(lw)
        ctx.set_line_cap(cairo.LINE_CAP_SQUARE)
        mx = x + w / 2.0
        my = y + h / 2.0
        r = min(w, h) * 0.35
        if ch == "─":
            ctx.move_to(x, my)
            ctx.line_to(x + w, my)
            ctx.stroke()
        elif ch == "│":
            ctx.move_to(mx, y)
            ctx.line_to(mx, y + h)
            ctx.stroke()
        elif ch == "╭":
            ctx.move_to(x + w, my)
            ctx.arc_negative(mx + r, my + r, r, -math.pi / 2.0, math.pi)
            ctx.line_to(mx, y + h)
            ctx.stroke()
        elif ch == "╮":
            ctx.move_to(x, my)
            ctx.arc(mx - r, my + r, r, -math.pi / 2.0, 0.0)
            ctx.line_to(mx, y + h)
            ctx.stroke()
        elif ch == "╰":
            ctx.move_to(mx, y)
            ctx.arc_negative(mx + r, my - r, r, math.pi, math.pi / 2.0)
            ctx.line_to(x + w, my)
            ctx.stroke()
        elif ch == "╯":
            ctx.move_to(mx, y)
            ctx.arc(mx - r, my - r, r, 0.0, math.pi / 2.0)
            ctx.line_to(x, my)
            ctx.stroke()
        elif ch == "┌":
            ctx.move_to(mx, y + h)
            ctx.line_to(mx, my)
            ctx.line_to(x + w, my)
            ctx.stroke()
        elif ch == "┐":
            ctx.move_to(x, my)
            ctx.line_to(mx, my)
            ctx.line_to(mx, y + h)
            ctx.stroke()
        elif ch == "└":
            ctx.move_to(mx, y)
            ctx.line_to(mx, my)
            ctx.line_to(x + w, my)
            ctx.stroke()
        elif ch == "┘":
            ctx.move_to(x, my)
            ctx.line_to(mx, my)
            ctx.line_to(mx, y)
            ctx.stroke()
        elif ch == "├":
            ctx.move_to(mx, y)
            ctx.line_to(mx, y + h)
            ctx.stroke()
            ctx.move_to(mx, my)
            ctx.line_to(x + w, my)
            ctx.stroke()
        elif ch == "┤":
            ctx.move_to(mx, y)
            ctx.line_to(mx, y + h)
            ctx.stroke()
            ctx.move_to(x, my)
            ctx.line_to(mx, my)
            ctx.stroke()
        elif ch == "┬":
            ctx.move_to(x, my)
            ctx.line_to(x + w, my)
            ctx.stroke()
            ctx.move_to(mx, my)
            ctx.line_to(mx, y + h)
            ctx.stroke()
        elif ch == "┴":
            ctx.move_to(x, my)
            ctx.line_to(x + w, my)
            ctx.stroke()
            ctx.move_to(mx, y)
            ctx.line_to(mx, my)
            ctx.stroke()
        elif ch == "┼":
            ctx.move_to(x, my)
            ctx.line_to(x + w, my)
            ctx.stroke()
            ctx.move_to(mx, y)
            ctx.line_to(mx, y + h)
            ctx.stroke()
        elif ch in ("▰", "▱"):
            inset_y = h * 0.26
            slant = w * 0.22
            pts = [
                (x + slant + 1, y + inset_y),
                (x + w - 1, y + inset_y),
                (x + w - slant - 1, y + h - inset_y),
                (x + 1, y + h - inset_y),
            ]
            ctx.move_to(*pts[0])
            for pt in pts[1:]:
                ctx.line_to(*pt)
            ctx.close_path()
            if ch == "▰":
                ctx.fill()
            else:
                ctx.set_line_width(max(1.2, w * 0.08))
                ctx.stroke()
        ctx.restore()

    parsed_rows = []
    for row_idx, row in enumerate(rows[:height_cells]):
        y = pad_y + row_idx * cell_h
        col = 0
        parsed_row = []
        for run in row:
            if not isinstance(run, list) or len(run) < 4:
                continue
            text, fg_raw, bg_raw, flags = run[0], run[1], run[2], int(run[3])
            fg = tuple(fg_raw) if fg_raw is not None else default_fg
            bg = tuple(bg_raw) if bg_raw is not None else default_bg
            if flags & 16:  # REVERSED
                fg, bg = bg, fg
            if flags & 4:  # DIM
                fg = tuple((c * 58 + b * 42) // 100 for c, b in zip(fg, bg))
            clusters = list(_iter_cell_clusters(text))
            run_cols = len(clusters)
            if bg != default_bg and run_cols > 0:
                ctx.set_source_rgb(*(c / 255.0 for c in bg))
                ctx.rectangle(pad_x + col * cell_w, y, run_cols * cell_w, cell_h)
                ctx.fill()
            parsed_row.append((col, clusters, fg, flags))
            col += run_cols
        parsed_rows.append(parsed_row)

    layout = Pango.Layout.new(pctx)
    for row_idx, parsed_row in enumerate(parsed_rows):
        y = pad_y + row_idx * cell_h
        for col, clusters, fg, flags in parsed_row:
            rgb = tuple(c / 255.0 for c in fg)
            desc = bold_desc if (flags & 1) else (italic_desc if (flags & 2) else base_desc)
            layout.set_font_description(desc)
            c_col = col
            buf: list[str] = []
            buf_col = c_col

            def flush() -> None:
                if not buf:
                    return
                s = "".join(buf)
                if s.strip():
                    ctx.set_source_rgb(*rgb)
                    layout.set_text(s, -1)
                    ctx.move_to(pad_x + buf_col * cell_w, y)
                    PangoCairo.show_layout(ctx, layout)
                buf.clear()

            for cl in clusters:
                if len(cl) == 1 and 32 <= ord(cl) < 127:
                    if not buf:
                        buf_col = c_col
                    buf.append(cl)
                    c_col += 1
                else:
                    flush()
                    if cl in box_chars:
                        draw_box_char(cl, pad_x + c_col * cell_w, y, cell_w, cell_h, rgb)
                    elif cl.strip() and ord(cl[0]) >= 32 and ord(cl[0]) != 0x10EEEE:
                        ctx.set_source_rgb(*rgb)
                        layout.set_text(cl, -1)
                        _, log = layout.get_pixel_extents()
                        vis_cells = _glyph_visual_cells(cl)
                        avail_w = vis_cells * cell_w
                        ctx.save()
                        if log.width > avail_w * 1.15 and log.width > 0:
                            scale = avail_w / float(log.width)
                            ctx.translate(
                                pad_x + c_col * cell_w,
                                y + (cell_h - log.height * scale) / 2.0,
                            )
                            ctx.scale(scale, scale)
                        else:
                            gl_base = layout.get_baseline() / Pango.SCALE
                            dy = baseline - gl_base
                            dx = max(0.0, (avail_w - log.width) / 2.0) if vis_cells > 1 else 0.0
                            ctx.translate(pad_x + c_col * cell_w + dx, y + dy)
                        ctx.move_to(0, 0)
                        PangoCairo.show_layout(ctx, layout)
                        ctx.restore()
                    c_col += 1
            flush()
            if (flags & 8) and c_col > col:  # UNDERLINED
                ctx.set_source_rgb(*rgb)
                ctx.set_line_width(max(1.5, cell_h * 0.06))
                ctx.move_to(pad_x + col * cell_w, y + cell_h - 3)
                ctx.line_to(pad_x + c_col * cell_w, y + cell_h - 3)
                ctx.stroke()

    png_buf = io.BytesIO()
    surf.write_to_png(png_buf)
    png_buf.seek(0)
    return Image.open(png_buf).convert("RGB")


def _find_headless_kitty_script() -> Path | None:
    """Locate our forked kitty's headless EGL renderer if installed."""
    candidates: list[Path] = []
    env_path = os.environ.get("JCODE_KITTY_HEADLESS_SCRIPT")
    if env_path:
        candidates.append(Path(env_path))
    candidates.append(Path.home() / "kitty" / "headless_render.py")
    for script in candidates:
        if script.is_file() and (script.parent / "kitty" / "opengl.so").is_file():
            return script
    return None


def _render_cells_frame_kitty_headless(data: dict) -> Image.Image | None:
    """Render via our forked kitty's real offscreen EGL/OpenGL pipeline."""
    script = _find_headless_kitty_script()
    if script is None:
        return None
    with tempfile.TemporaryDirectory() as tmp:
        cells_path = Path(tmp) / "cells.json"
        out_path = Path(tmp) / "out.png"
        cells_path.write_text(json.dumps(data), encoding="utf-8")
        res = subprocess.run(
            [sys.executable, str(script), "--cells", str(cells_path), "--output", str(out_path)],
            capture_output=True,
            text=True,
            timeout=15,
        )
        if res.returncode != 0 or not out_path.is_file():
            return None
        with Image.open(out_path) as img:
            return img.convert("RGB")


def render_cells_frame(
    data: dict,
    *,
    font_size: int = 22,
    padding: int = 20,
) -> Image.Image:
    """Render a jcode `client:cells` JSON frame with exact RGB colors and styles."""
    kitty_img = _render_cells_frame_kitty_headless(data)
    if kitty_img is not None:
        return kitty_img
    if HAS_PANGOCAIRO:
        return _render_cells_frame_pangocairo(data)
    return _render_cells_frame_pillow(data, font_size=font_size, padding=padding)


def _render_cells_frame_pillow(
    data: dict,
    *,
    font_size: int = 22,
    padding: int = 20,
) -> Image.Image:
    """Fallback Pillow renderer when PangoCairo is unavailable."""
    width_cells = max(1, int(data.get("width", 80)))
    height_cells = max(1, int(data.get("height", 24)))
    rows = data.get("rows") or []

    font = load_mono_font(font_size)
    bold_font = font
    italic_font = font
    for candidate in (
        "/usr/share/fonts/TTF/JetBrainsMonoNerdFontMono-Bold.ttf",
        "/usr/share/fonts/noto/NotoSansMono-Bold.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSansMono-Bold.ttf",
    ):
        if Path(candidate).is_file():
            try:
                bold_font = ImageFont.truetype(candidate, size=font_size)
                break
            except OSError:
                continue
    for candidate in (
        "/usr/share/fonts/TTF/JetBrainsMonoNerdFontMono-LightItalic.ttf",
        "/usr/share/fonts/TTF/JetBrainsMonoNerdFont-LightItalic.ttf",
        "/usr/share/fonts/TTF/JetBrainsMonoNerdFontMono-Italic.ttf",
        "/usr/share/fonts/TTF/JetBrainsMonoNLNerdFont-Italic.ttf",
    ):
        if Path(candidate).is_file():
            try:
                italic_font = ImageFont.truetype(candidate, size=font_size)
                break
            except OSError:
                continue

    cell_w = max(8, int(round(font.getlength("M"))))
    cell_h = max(font_size + 4, int(round(font_size * 1.32)))

    img_w = width_cells * cell_w + padding * 2
    img_h = height_cells * cell_h + padding * 2
    default_bg = (0, 0, 0)
    default_fg = TEXT_COLOR

    img = Image.new("RGB", (img_w, img_h), default_bg)
    draw = ImageDraw.Draw(img)

    # Pass 1: paint all cell backgrounds first so descenders from row N are
    # never clipped by row N+1's background rectangle.
    parsed_rows: list[list[tuple[int, str, tuple[int, int, int], tuple[int, int, int], int]]] = []
    for row_idx, row in enumerate(rows[:height_cells]):
        y = padding + row_idx * cell_h
        col = 0
        parsed_row = []
        for run in row:
            if not isinstance(run, list) or len(run) < 4:
                continue
            text, fg_raw, bg_raw, flags = run[0], run[1], run[2], int(run[3])
            fg = tuple(fg_raw) if fg_raw is not None else default_fg
            bg = tuple(bg_raw) if bg_raw is not None else default_bg
            if flags & 16:  # REVERSED
                fg, bg = bg, fg
            if flags & 4:  # DIM
                fg = tuple((c * 55 + b * 45) // 100 for c, b in zip(fg, bg))
            x0 = padding + col * cell_w
            run_cols = len(text)
            if bg != default_bg and run_cols > 0:
                draw.rectangle([x0, y, x0 + run_cols * cell_w, y + cell_h], fill=bg)
            parsed_row.append((col, text, fg, bg, flags))
            col += run_cols
        parsed_rows.append(parsed_row)

    # Fallback font for symbols missing from JetBrainsMono Nerd Font (e.g. ★).
    symbol_font = font
    for candidate in (
        "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
        "/usr/share/fonts/noto/NotoSansSymbols2-Regular.ttf",
    ):
        if Path(candidate).is_file():
            try:
                symbol_font = ImageFont.truetype(candidate, size=font_size)
                break
            except OSError:
                continue

    # Pass 2: draw glyphs, crisp vector parallelograms (▰/▱), and cell-aligned
    # box-drawing / symbol glyphs so corners join cleanly and ★ never tofu-boxes.
    special_chars = set("▰▱★☆─│╭╮╰╯┌┐└┘")
    for row_idx, parsed_row in enumerate(parsed_rows):
        y = padding + row_idx * cell_h
        for col, text, fg, _bg, flags in parsed_row:
            if flags & 1:
                run_font = bold_font
            elif flags & 2:
                run_font = italic_font
            else:
                run_font = font
            x0 = padding + col * cell_w
            run_cols = len(text)
            if any(ch in special_chars for ch in text):
                for i, ch in enumerate(text):
                    cx = x0 + i * cell_w
                    if ch in ("▰", "▱"):
                        skew = max(2, cell_w // 5)
                        pad_x = max(1, cell_w // 10)
                        pad_y = max(4, cell_h // 4)
                        poly = [
                            (cx + pad_x + skew, y + pad_y),
                            (cx + cell_w - pad_x, y + pad_y),
                            (cx + cell_w - pad_x - skew, y + cell_h - pad_y),
                            (cx + pad_x, y + cell_h - pad_y),
                        ]
                        if ch == "▰":
                            draw.polygon(poly, fill=fg)
                        else:
                            draw.polygon(poly, outline=fg, width=2)
                    elif ch in ("★", "☆"):
                        draw.text((cx, y + 1), ch, fill=fg, font=symbol_font)
                    elif ch == "─":
                        mid_y = y + cell_h // 2
                        draw.line([cx, mid_y, cx + cell_w, mid_y], fill=fg, width=2)
                    elif ch == "│":
                        mid_x = cx + cell_w // 2
                        draw.line([mid_x, y, mid_x, y + cell_h], fill=fg, width=2)
                    elif ch in ("╭", "┌"):
                        mid_x = cx + cell_w // 2
                        mid_y = y + cell_h // 2
                        draw.line([mid_x, mid_y, cx + cell_w, mid_y], fill=fg, width=2)
                        draw.line([mid_x, mid_y, mid_x, y + cell_h], fill=fg, width=2)
                    elif ch in ("╮", "┐"):
                        mid_x = cx + cell_w // 2
                        mid_y = y + cell_h // 2
                        draw.line([cx, mid_y, mid_x, mid_y], fill=fg, width=2)
                        draw.line([mid_x, mid_y, mid_x, y + cell_h], fill=fg, width=2)
                    elif ch in ("╰", "└"):
                        mid_x = cx + cell_w // 2
                        mid_y = y + cell_h // 2
                        draw.line([mid_x, y, mid_x, mid_y], fill=fg, width=2)
                        draw.line([mid_x, mid_y, cx + cell_w, mid_y], fill=fg, width=2)
                    elif ch in ("╯", "┘"):
                        mid_x = cx + cell_w // 2
                        mid_y = y + cell_h // 2
                        draw.line([mid_x, y, mid_x, mid_y], fill=fg, width=2)
                        draw.line([cx, mid_y, mid_x, mid_y], fill=fg, width=2)
                    elif ch != " ":
                        draw.text((cx, y + 1), ch, fill=fg, font=run_font)
            elif text.strip():
                draw.text((x0, y + 1), text, fill=fg, font=run_font)
            if (flags & 8) and run_cols > 0:  # UNDERLINED
                draw.line([x0, y + cell_h - 3, x0 + run_cols * cell_w, y + cell_h - 3], fill=fg, width=2)

    return img


def compute_diff_bbox(
    before: Image.Image,
    after: Image.Image,
    *,
    threshold: int = 18,
) -> tuple[int, int, int, int] | None:
    """Return the (x0, y0, x1, y1) bounding box where before and after differ."""
    w = min(before.width, after.width)
    h = min(before.height, after.height)
    if w <= 0 or h <= 0:
        return None
    b = before.crop((0, 0, w, h)).convert("RGB")
    a = after.crop((0, 0, w, h)).convert("RGB")
    diff = ImageChops.difference(b, a).convert("L")
    mask = diff.point(lambda v: 255 if v >= threshold else 0)
    return mask.getbbox()


def compose_before_after(
    before_img: Image.Image,
    after_img: Image.Image,
    *,
    before_label: str = "Before",
    after_label: str = "After",
    title: str | None = None,
    highlight_diff: bool = True,
    auto_crop: bool = False,
    crop_pad: int = 48,
) -> Image.Image:
    before = before_img.convert("RGB")
    after = after_img.convert("RGB")

    # Preserve identical 1:1 scale when heights differ by padding the shorter
    # panel vertically with CARD_BG (not terminal black) so it never looks like
    # trailing empty terminal rows below the overscroll status line.
    target_h = max(before.height, after.height)
    if before.height != target_h:
        padded = Image.new("RGB", (before.width, target_h), CARD_BG)
        padded.paste(before, (0, 0))
        before = padded
    if after.height != target_h:
        padded = Image.new("RGB", (after.width, target_h), CARD_BG)
        padded.paste(after, (0, 0))
        after = padded

    diff_bbox = compute_diff_bbox(before, after) if (highlight_diff or auto_crop) else None
    if auto_crop and diff_bbox is not None:
        x0, y0, x1, y1 = diff_bbox
        cx0 = max(0, x0 - crop_pad)
        cy0 = max(0, y0 - crop_pad)
        cx1 = min(min(before.width, after.width), x1 + crop_pad)
        cy1 = min(min(before.height, after.height), y1 + crop_pad)
        before = before.crop((cx0, cy0, cx1, cy1))
        after = after.crop((cx0, cy0, cx1, cy1))
        target_h = max(before.height, after.height)
        diff_bbox = (x0 - cx0, y0 - cy0, x1 - cx0, y1 - cy0)

    ui_scale = max(1.0, min(2.0, target_h / 650.0))
    outer_pad = round(24 * ui_scale)
    gap = round(20 * ui_scale)
    card_pad = round(10 * ui_scale)
    badge_h = round(34 * ui_scale)
    title_h = round(38 * ui_scale) if title else 0

    card_w_before = before.width + card_pad * 2
    card_w_after = after.width + card_pad * 2
    card_h = badge_h + target_h + card_pad * 2

    total_w = outer_pad * 2 + card_w_before + gap + card_w_after
    total_h = outer_pad * 2 + title_h + card_h

    canvas = Image.new("RGB", (total_w, total_h), BG_COLOR)
    draw = ImageDraw.Draw(canvas)
    title_font = load_mono_font(round(18 * ui_scale))
    badge_font = load_mono_font(round(14 * ui_scale))

    top_y = outer_pad
    if title:
        draw.text((outer_pad, top_y + round(4 * ui_scale)), title, fill=TITLE_COLOR, font=title_font)
        top_y += title_h

    def draw_panel(
        x: int,
        panel_w: int,
        img: Image.Image,
        label: str,
        badge_bg: tuple[int, int, int],
        badge_fg: tuple[int, int, int],
    ) -> None:
        draw.rounded_rectangle(
            [x, top_y, x + panel_w - 1, top_y + card_h - 1],
            radius=round(10 * ui_scale),
            fill=CARD_BG,
            outline=CARD_BORDER,
            width=max(1, round(ui_scale)),
        )
        pill_x0 = x + card_pad
        pill_y0 = top_y + round(7 * ui_scale)
        text_box = badge_font.getbbox(label)
        pill_w = (text_box[2] - text_box[0]) + round(18 * ui_scale)
        pill_h = round(24 * ui_scale)
        draw.rounded_rectangle(
            [pill_x0, pill_y0, pill_x0 + pill_w, pill_y0 + pill_h],
            radius=round(6 * ui_scale),
            fill=badge_bg,
        )
        draw.text(
            (pill_x0 + round(9 * ui_scale), pill_y0 + round(3 * ui_scale)),
            label,
            fill=badge_fg,
            font=badge_font,
        )
        img_x0 = x + card_pad
        img_y0 = top_y + badge_h + card_pad
        canvas.paste(img, (img_x0, img_y0))
        if highlight_diff and diff_bbox is not None:
            dx0, dy0, dx1, dy1 = diff_bbox
            pad = 6
            bx0 = img_x0 + max(0, dx0 - pad)
            by0 = img_y0 + max(0, dy0 - pad)
            bx1 = img_x0 + min(img.width - 1, dx1 + pad)
            by1 = img_y0 + min(img.height - 1, dy1 + pad)
            box_width = max(2, min(4, target_h // 250 + 2))
            draw.rounded_rectangle(
                [bx0, by0, bx1, by1],
                radius=6,
                outline=badge_fg,
                width=box_width,
            )

    draw_panel(
        outer_pad,
        card_w_before,
        before,
        before_label,
        BEFORE_BADGE_BG,
        BEFORE_BADGE_FG,
    )
    draw_panel(
        outer_pad + card_w_before + gap,
        card_w_after,
        after,
        after_label,
        AFTER_BADGE_BG,
        AFTER_BADGE_FG,
    )
    return canvas


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--before", type=Path, help="Path to before PNG image")
    parser.add_argument("--after", type=Path, help="Path to after PNG image")
    parser.add_argument("--before-text", type=Path, help="Path to before TUI frame text")
    parser.add_argument("--after-text", type=Path, help="Path to after TUI frame text")
    parser.add_argument("--before-cells", type=Path, help="Path to before `client:cells` JSON")
    parser.add_argument("--after-cells", type=Path, help="Path to after `client:cells` JSON")
    parser.add_argument("--before-crop-rows", default=None, help="Optional 0-based start:end row slice for before cells")
    parser.add_argument("--after-crop-rows", default=None, help="Optional 0-based start:end row slice for after cells")
    parser.add_argument("--crop-rows", default=None, help="Optional 0-based start:end row slice for --cells")
    parser.add_argument("--cells", type=Path, help="Render a single `client:cells` JSON to PNG")
    parser.add_argument("--before-label", default="Before", help="Badge label for before panel")
    parser.add_argument("--after-label", default="After", help="Badge label for after panel")
    parser.add_argument("--title", default=None, help="Optional header title above both panels")
    parser.add_argument(
        "--no-highlight-diff",
        action="store_true",
        help="Disable drawing red/green highlight boxes around the changed region",
    )
    parser.add_argument(
        "--auto-crop",
        action="store_true",
        help="Auto-crop both panels around the changed region with padding",
    )
    parser.add_argument(
        "--sanitize",
        action="store_true",
        help="Redact emails, home directory usernames, and API key prefixes in cell captures",
    )
    parser.add_argument("--output", type=Path, required=True, help="Output PNG path")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    if args.cells:
        data = crop_cells_rows(
            json.loads(args.cells.read_text(encoding="utf-8")),
            args.crop_rows,
        )
        if args.sanitize:
            data = sanitize_cells_frame(data)
        rendered = render_cells_frame(data)
        args.output.parent.mkdir(parents=True, exist_ok=True)
        rendered.save(args.output, format="PNG")
        print(f"Wrote {args.output} ({rendered.width}x{rendered.height})")
        return 0
    if args.before and args.after:
        before_img = Image.open(args.before)
        after_img = Image.open(args.after)
    elif args.before_cells and args.after_cells:
        before_data = crop_cells_rows(
            json.loads(args.before_cells.read_text(encoding="utf-8")),
            args.before_crop_rows,
        )
        after_data = crop_cells_rows(
            json.loads(args.after_cells.read_text(encoding="utf-8")),
            args.after_crop_rows,
        )
        if args.sanitize:
            before_data = sanitize_cells_frame(before_data)
            after_data = sanitize_cells_frame(after_data)
        before_img = render_cells_frame(before_data)
        after_img = render_cells_frame(after_data)
    elif args.before_text and args.after_text:
        before_img = render_text_frame(args.before_text.read_text(encoding="utf-8"))
        after_img = render_text_frame(args.after_text.read_text(encoding="utf-8"))
    else:
        print(
            "Provide --cells, (--before and --after), (--before-cells and --after-cells), or (--before-text and --after-text)",
            file=sys.stderr,
        )
        return 2

    composed = compose_before_after(
        before_img,
        after_img,
        before_label=args.before_label,
        after_label=args.after_label,
        title=args.title,
        highlight_diff=not args.no_highlight_diff,
        auto_crop=args.auto_crop,
    )
    args.output.parent.mkdir(parents=True, exist_ok=True)
    composed.save(args.output, format="PNG")
    print(f"Wrote {args.output} ({composed.width}x{composed.height})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

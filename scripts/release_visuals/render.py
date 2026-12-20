#!/usr/bin/env python3
"""Render example sessions in two actual CLI releases. See README.md for the scene format."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

from PIL import Image, ImageChops

if __package__:
    from .releases import published
else:
    from releases import published

HERE = Path(__file__).resolve().parent
CACHE = Path(os.environ.get('XDG_CACHE_HOME', Path.home() / '.cache')) / 'jcode'
SIDES = ('before', 'after')
PUBLIC = ('before', 'after', 'title', 'caption', 'alt_before', 'alt_after')
# Reject rather than edit text in a screenshot. Raw frames never enter the public tree.
PRIVATE = re.compile(r'/(?:home|Users|tmp|root|run/user|var/tmp)/|\.jcode/|[\w.+-]+@[\w.-]+\.[a-z]{2,}|'
                     r'\b(?:sk-|gh[pousr]_|github_pat_|Bearer |offline-visual-fixture)|\b[\w-]{40,}\b', re.I)


def validate(scene, slug):
    if not re.fullmatch('[a-z0-9]+(-[a-z0-9]+)*', slug):
        raise ValueError('Use a lowercase scene slug')
    for field in PUBLIC:
        text = scene[field]
        if not isinstance(text, str) or not text.strip() or PRIVATE.search(text):
            raise ValueError(f'Invalid or private {field}')
    for side in SIDES:
        if not re.fullmatch(r'v[0-9]+\.[0-9]+\.[0-9]+', scene[side]):
            raise ValueError(f'Expected a release tag for {side}')
        if re.search(scene['expect'][side], ''):
            raise ValueError('A nonempty visible state assertion is required for each release')
    if tuple(map(int, scene['before'][1:].split('.'))) >= tuple(map(int, scene['after'][1:].split('.'))):
        raise ValueError('Expected an older release on the left')
    cols, rows = scene['size']
    if type(cols) is not int or type(rows) is not int or not (20 <= cols <= 240 and 6 <= rows <= 120):
        raise ValueError('Invalid scene geometry')
    if not isinstance(scene['history'], dict):
        raise ValueError('Expected a history object')
    for pattern in (scene['ready'], scene['crop']['first'], scene['crop']['last']):
        if re.search(pattern, ''):
            raise ValueError('Use nonempty readiness and crop anchors')
    for step in scene.get('steps', []):
        if not isinstance(step, dict) or len(step) != 1:
            raise ValueError('Expected one action per step')
        match step:
            case {'event': {'type': str()}} | {'keys': str()}:
                pass
            case {'wait': str(pattern)} if not re.search(pattern, ''):
                pass
            case _:
                raise ValueError(f'Invalid scene step: {step}')


def crop(frame, lines, cell, scene, side):
    """Anchor each side independently to text in Kitty's parsed *terminal*, not a log."""
    def row(pattern, start):
        for i in range(start, len(lines)):
            if re.search(pattern, lines[i]):
                return i
        raise ValueError(f'{side} crop anchor not visible: {pattern!r}')

    box = scene['crop']
    top = row(box['first'], 0)
    bottom = row(box['last'], top) + 1
    text = '\n'.join(lines[top:bottom])
    if PRIVATE.search(text):
        raise ValueError(f'Possible private data in {side} crop. Use only fixture data and trim chrome.')
    if not re.search(scene['expect'][side], text, re.MULTILINE):
        raise ValueError(f'The {side} state assertion falls outside the crop')
    return frame.crop((0, top * cell[1], frame.width, bottom * cell[1]))


def snapshot(scene, side, binary, root):
    with tempfile.TemporaryDirectory(prefix='jv-', dir=os.environ.get('JCODE_SCRATCH_DIR')) as work:
        png = Path(work) / 'frame.png'
        env = {'PATH': os.defpath, 'HOME': work, 'LANG': 'C.UTF-8', 'LIBGL_ALWAYS_SOFTWARE': '1',
               'LP_NUM_THREADS': '2', 'TZ': 'UTC'}
        command = ['unshare', '--user', '--map-root-user', '--net', '--pid', '--fork', '--kill-child',
                   '--mount-proc', sys.executable, '-I', HERE / 'capture.py', root, binary, side, png]
        proc = subprocess.run(command, env=env, cwd=work, input=json.dumps(scene),
                              capture_output=True, text=True, timeout=35)
        if proc.returncode or 'Traceback' in proc.stderr or 'Error:' in proc.stderr:
            raise RuntimeError(f'{scene[side]} capture failed ({proc.returncode}): {proc.stderr[-1600:]}')
        evidence = json.loads(proc.stdout)
        lines = evidence.pop('lines')
        with Image.open(png) as frame:
            return crop(frame, lines, evidence['cell'], scene, side), evidence


def stable(scene, side, binary, root):
    image, evidence = snapshot(scene, side, binary, root)
    repeat, proof = snapshot(scene, side, binary, root)
    if image.size != repeat.size or proof != evidence or ImageChops.difference(image, repeat).getbbox():
        raise ValueError(f'Unstable {side} capture. Exclude clocks, live widgets and animation.')
    return image, evidence


def panels(images, cell):
    """Equalize panel size with paper around the original pixels. Never rescale or redraw."""
    w, h = cell
    size = (max(im.width for im in images) + 2*w, max(im.height for im in images) + 2*h)
    for image in images:
        panel = Image.new('RGB', size, '#11151c')
        panel.paste(image, (w, h))
        yield panel


def regions(a, b, cell):
    """Locate changed ink, including color-only differences, in contiguous bands of rows."""
    if a.size != b.size:
        raise ValueError('Mismatched panel sizes')
    r, g, blue = ImageChops.difference(a, b).split()
    mask = ImageChops.lighter(r, ImageChops.lighter(g, blue)).point(lambda n: 255 if n >= 18 else 0)
    boxes = []
    height = cell[1]
    for y in range(0, mask.height, height):
        box = mask.crop((0, y, mask.width, y + height)).getbbox()
        if not box:
            continue
        left, top, right, bottom = box
        top += y
        bottom += y
        if boxes and top - boxes[-1][3] < height and left < boxes[-1][2] and right > boxes[-1][0]:
            l, t, r, _ = boxes.pop()
            left, top, right = min(l, left), t, max(r, right)
        boxes.append((left, top, right, bottom))
    if not boxes:
        raise ValueError('No visible change in this scene')
    result = []
    for left, top, right, bottom in boxes:
        # A reflowed block (e.g. a picker) often shares a prefix on every
        # line. Draw around the block, never through those shared glyphs.
        if bottom - top > height * 2:
            left, right = cell[0], a.width - cell[0]
        x, y = max(0, left - 9), max(0, top - 6)
        result.append([x, y, min(a.width, right + 9) - x, min(a.height, bottom + 6) - y])
    return result


def export(folder, images, metadata, check):
    if not check:
        folder.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=None if check else folder) as tmp:
        stage = Path(tmp)
        for side, panel in zip(SIDES, images):
            panel.save(stage / f'{side}.webp', lossless=True, method=6)
        (stage / 'comparison.json').write_text(json.dumps(metadata, ensure_ascii=False, indent=2) + '\n')
        for name in ('before.webp', 'after.webp', 'comparison.json'):
            dest = folder / name
            if check:
                if not dest.is_file() or dest.read_bytes() != (stage / name).read_bytes():
                    raise ValueError(f'Out of date: {dest}')
            else:
                (stage / name).replace(dest)


def discord_png(args, slug, scene, images, boxes):
    out = args.discord_dir / f"{scene['after']}-{slug}-before-after.png"
    with tempfile.TemporaryDirectory() as tmp:
        files = [Path(tmp) / f'{side}.png' for side in SIDES]
        for image, file in zip(images, files):
            image.save(file)
        focus = (min(x for x, _, _, _ in boxes), min(y for _, y, _, _ in boxes),
                 max(x+w for x, _, w, _ in boxes), max(y+h for _, y, _, h in boxes))
        subprocess.run([args.composer, '--before', files[0], '--after', files[1],
                        '--before-label', 'Before · ' + scene['before'], '--after-label', 'After · ' + scene['after'],
                        '--title', scene['title'], '--focus', *map(str, focus),
                        '--highlight-side', scene.get('highlight_side', 'both'), '--output', out], check=True)


def render(args, path):
    source = path.read_bytes()
    scene = json.loads(source)
    slug = path.stem
    validate(scene, slug)
    binaries = []
    for side in SIDES:
        version = scene[side]
        exe = (args.bin_dir / version[1:] / 'jcode' if args.bin_dir else
               published(version, CACHE / 'visual-releases'))
        binaries.append(exe.resolve(strict=True))
    root = args.kitty.resolve(strict=True)
    with ThreadPoolExecutor(max_workers=2) as pool:
        results = [pool.submit(stable, scene, side, exe, root) for side, exe in zip(SIDES, binaries)]
        (a, before), (b, after) = [f.result() for f in results]
    cell = before['cell']
    if cell != after['cell'] or a.width != b.width or before['sha256'] == after['sha256']:
        raise ValueError('Expected different binaries and identical terminal geometry')
    images = tuple(panels([a, b], cell))
    boxes = regions(*images, cell)
    metadata = {k: scene[k] for k in PUBLIC}
    metadata.update(width=images[0].width, height=images[0].height, regions=boxes,
                    source={'renderer': 'kitty-egl', 'size': scene['size'], 'before': before, 'after': after,
                            'scene_sha256': hashlib.sha256(source).hexdigest()})
    folder = args.output / scene['after'] / slug
    export(folder, images, metadata, args.check)
    if args.discord_dir:
        discord_png(args, slug, scene, images, boxes)
    print(f"{scene['before']} -> {scene['after']}  {slug}  {images[0].size}  {len(boxes)} regions", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('scenes', type=Path, nargs='+', help='One or more scene JSON files')
    parser.add_argument('--kitty', type=Path, default=CACHE / 'kitty-render', help='Patched Kitty tree')
    parser.add_argument('--bin-dir', type=Path, help='Use local VERSION/jcode executables instead of gh releases')
    parser.add_argument('--output', type=Path, required=True, help='Output root for versioned scene folders')
    parser.add_argument('--check', action='store_true', help='Verify existing website output without changing it')
    parser.add_argument('--discord-dir', type=Path, help='Also write the single-image Discord diffs')
    parser.add_argument('--composer', type=Path, default=HERE.parents[1] / 'target/debug/jcode-compose')
    args = parser.parse_args()
    if args.check and args.discord_dir:
        parser.error('--check cannot write Discord assets')
    for path in args.scenes:
        render(args, path)


if __name__ == '__main__':
    main()

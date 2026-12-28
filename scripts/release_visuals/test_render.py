"""Offline tests. No network access, native Kitty build or release downloads required."""
import io
import json
import os
import tarfile
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, call, patch

from PIL import Image

if __package__:
    from . import releases, render
else:
    import releases
    import render


SCENES = Path(__file__).resolve().parents[2] / 'changelog/visuals'


class SceneTests(unittest.TestCase):
    def test_committed_scenes_match_their_releases(self):
        paths = sorted(SCENES.glob('*/*.json'))
        self.assertTrue(paths)
        for path in paths:
            with self.subTest(path=path):
                scene = json.loads(path.read_text())
                render.validate(scene, path.stem)
                self.assertEqual(path.parent.name, scene['after'])

    def test_invalid_scenes_fail_before_download(self):
        scene = json.loads((SCENES / 'v1.10.0/quiet-search.json').read_text())
        for change in ({'before': 'v1.10.1'}, {'after': 'v1.9.0'}, {'caption': 'user@example.com'},
                       {'title': '/home/demo/project'}, {'size': [24, 400]}, {'steps': [{'sleep': 1}]},
                       {'steps': [{'keys': 'a', 'wait': 'b'}]}, {'expect': {'before': '.*', 'after': 'ok'}}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                render.validate({**scene, **change}, 'search')
        with self.assertRaises(ValueError):
            render.validate(scene, '../search')
        with self.assertRaisesRegex(TypeError, 'history'):
            render.validate({**scene, 'history': []}, 'search')

    def test_crop_requires_visible_assertion_and_excludes_private_text(self):
        scene = {'crop': {'first': 'Example', 'last': '^Done'}, 'expect': {'before': 'Example\nDone'}}
        frame = Image.new('RGB', (60, 40))

        def crop(lines):
            return render.select_rows(frame, lines, (5, 10), scene, 'before')[0]

        self.assertEqual(crop(['/home/demo', 'Example', 'Done', 'clock']).size, (60, 20))
        for private in ('/home/demo', 'offline-visual-fixture'):
            with self.subTest(private=private), self.assertRaisesRegex(ValueError, 'private data'):
                crop(['Example', 'Done ' + private])
        with self.assertRaisesRegex(ValueError, 'not visible'):
            crop(['Example', 'missing'])
        with self.assertRaisesRegex(ValueError, 'outside the crop'):
            crop(['Example', 'unrelated', 'Done'])

    def test_new_releases_require_normal_full_terminals(self):
        scene = json.loads((SCENES / 'v1.12.0/held-input.json').read_text())
        for version in ('v1.12.0', 'v1.12.1', 'v1.100.0', 'v2.0.0'):
            scene['after'] = version
            render.validate(scene, 'held-input')
            cropped = scene.copy()
            cropped['crop'] = cropped.pop('focus')
            with self.assertRaisesRegex(ValueError, 'focus'):
                render.validate(cropped, 'held-input')
        for change in ({'crop': scene['focus']}, {'highlight_side': 'before'}, {'size': [64, 23]},
                       {'size': [63, 40]}, {'focus': {}}, {'focus': {'first': 'hello', 'last': '.*'}},
                       {'focus': {'first': 'a', 'last': 'b', 'left': 10}}, {'capture_when': ''}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                render.validate({**scene, **change}, 'held-input')

    def test_whole_screen_is_public_but_the_assertion_must_be_inside_the_outline(self):
        scene = {'size': [64, 24], 'focus': {'first': 'Example', 'last': '^Done'},
                 'expect': {'before': 'Example\nDone'}}
        lines = ['Header', 'Example', 'Done', *([''] * 20), 'Footer']
        frame = Image.new('RGB', (640, 480), render.BACKGROUND)
        for xy in [(0, 0), (19, 21), (55, 42), (639, 479)]:
            frame.putpixel(xy, (255, 255, 255))

        def select(image=frame):
            return render.select_rows(image, lines, (10, 20), scene, 'before')

        image, focus = select()
        self.assertEqual(focus, (19, 20, 56, 60))
        self.assertEqual(image.tobytes(), frame.tobytes())
        with self.assertRaisesRegex(ValueError, 'entire terminal'):
            select(frame.crop((0, 0, 640, 479)))
        for index, private in [(0, '/home/demo'), (23, 'user@example.com'), (23, 'offline-visual-fixture')]:
            lines[index] = private
            with self.assertRaisesRegex(ValueError, 'private data'):
                select()
            lines[index] = ''
        lines[2:4] = ['Not done', 'Done']
        with self.assertRaisesRegex(ValueError, 'outside the focus'):
            select()

    def test_paired_outlines_follow_reflow_and_ignore_unrelated_chrome(self):
        cell = (12, 28)
        a = Image.new('RGB', (768, 672), render.BACKGROUND)
        b = a.copy()
        a.paste('red', (12, 56, 96, 84))
        b.paste('red', (12, 140, 96, 168))
        b.putpixel((0, 0), (255, 255, 255))  # Version in the header
        old, new = (12, 56, 96, 84), (12, 140, 96, 168)
        with self.assertRaisesRegex(ValueError, 'No visible change'):
            render.paired_regions(a, b, cell, old, new)
        b.putpixel((14, 144), (0, 255, 0))
        self.assertEqual(render.paired_regions(a, b, cell, old, new),
                         [[15, 82, 102, 32], [15, 166, 102, 32]])
        before, after = render.panels((a, b), cell)
        for panel, source in ((before, a), (after, b)):
            self.assertEqual(panel.size, (792, 728))
            self.assertEqual(panel.crop((12, 28, 780, 700)).tobytes(), source.tobytes())

    def test_new_discord_cards_use_both_full_panels_without_cropping(self):
        scene = json.loads((SCENES / 'v1.12.0/held-input.json').read_text())
        args = SimpleNamespace(composer='jcode-compose', discord_dir=Path('discord'))
        panels = [Image.new('RGB', (820, 520)) for _ in range(2)]
        with patch.object(render.subprocess, 'run') as run:
            render.discord_png(args, 'held-input', scene, panels,
                               {'before_regions': [[10, 210, 180, 30]], 'regions': [[12, 190, 570, 40]]})
        command = run.call_args.args[0]
        self.assertEqual(command[command.index('--before-focus'):-2], [
            '--before-focus', '10', '210', '190', '240', '--after-focus', '12', '190', '582', '230'])
        self.assertNotIn('--auto-crop', command)

    @unittest.skipUnless(hasattr(os, 'setsid'), 'Unix PTY capture')
    def test_receipts_arrive_together_and_waits_and_keys_are_barriers(self):
        if __package__:
            from .capture import Session
        else:
            from capture import Session

        scene = {'ready': 'ready', 'steps': [
            {'event': {'type': 'exec'}}, {'event': {'type': 'done'}},
            {'wait': 'result'}, {'event': {'type': 'next'}}, {'keys': 'draft'},
        ], 'expect': {'before': 'draft'}, 'capture_when': 'phase'}
        transport = Mock()
        session = Session(transport.pty, None, scene)
        session.wait = transport.wait
        session.client = transport.socket
        session.play('before')
        self.assertEqual(transport.mock_calls, [
            call.wait('ready'), call.socket.sendall(b'{"type": "exec"}\n{"type": "done"}\n'),
            call.wait('result'), call.socket.sendall(b'{"type": "next"}\n'), call.pty.write(b'draft'),
            call.wait('draft', 0.25), call.wait('phase', settle=0),
        ])

    def test_stability_checks_both_evidence_and_pixels(self):
        frame = Image.new('RGB', (30, 30))
        for repeat in ((frame, {'version': 'changed'}), (Image.new('RGB', frame.size, 'red'), {})):
            with (patch.object(render, 'snapshot', side_effect=[(frame, {}), repeat]),
                  self.assertRaisesRegex(ValueError, 'Unstable')):
                render.stable({}, 'after', None, None)

    def test_highlights_detect_color_and_ignore_unchanged_rows(self):
        a = Image.new('RGB', (100, 100), 'white')
        b = a.copy()
        with self.assertRaisesRegex(ValueError, 'No visible change'):
            render.regions(a, b, (5, 10))
        b.putpixel((1, 1), (255, 255, 0))
        b.putpixel((98, 98), (255, 0, 255))
        self.assertEqual(render.regions(a, b, (5, 10)), [[0, 0, 11, 8], [89, 92, 11, 8]])

    def test_export_is_lossless_and_check_never_repairs_stale_files(self):
        images = tuple(render.panels([Image.new('RGB', (8, 8), 'red'), Image.new('RGB', (8, 16), 'blue')], (4, 8)))
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / 'example'
            render.export(root, images, {'title': 'Example'}, False)
            self.assertEqual({p.name for p in root.iterdir()}, {'before.webp', 'after.webp', 'comparison.json'})
            with Image.open(root / 'before.webp') as image:
                self.assertEqual(image.size, (16, 32))
                self.assertEqual(image.tobytes(), images[0].tobytes())
            render.export(root, images, {'title': 'Example'}, True)
            (root / 'after.webp').write_bytes(b'stale')
            with self.assertRaisesRegex(ValueError, 'Out of date'):
                render.export(root, images, {'title': 'Example'}, True)
            self.assertEqual((root / 'after.webp').read_bytes(), b'stale')


class ReleaseTests(unittest.TestCase):
    def test_only_unpack_one_verified_binary(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive, target = root / 'release.tar.gz', root / 'jcode'
            with tarfile.open(archive, 'w:gz') as package:
                for name in ('jcode-linux-x86_64', 'jcode-linux-x86_64.bin', '../other'):
                    entry = tarfile.TarInfo(name)
                    entry.size = len(name)
                    package.addfile(entry, io.BytesIO(name.encode()))
            with self.assertRaisesRegex(ValueError, 'digest mismatch'):
                releases.unpack(archive, target, 'sha256:wrong')
            self.assertFalse(target.exists())
            releases.unpack(archive, target, releases.digest(archive))
            self.assertEqual(target.read_bytes(), b'jcode-linux-x86_64.bin')
            self.assertEqual(set(root.iterdir()), {archive, target})

    def test_reject_drafts_prereleases_and_unverifiable_assets(self):
        info = {'tagName': 'v1.2.0', 'isDraft': False, 'isPrerelease': False, 'assets': [{'name': releases.ASSET}]}
        for change in ({'isDraft': True}, {'isPrerelease': True}, {'tagName': 'v1.2.1'}, {}):
            with (patch.object(releases.subprocess, 'check_output', return_value=json.dumps(info | change)),
                  self.assertRaises(ValueError)):
                releases.published('v1.2.0', None)


if __name__ == '__main__':
    unittest.main()

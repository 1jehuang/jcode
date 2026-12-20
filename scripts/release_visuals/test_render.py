"""Offline tests. No network access, native Kitty build or release downloads required."""
import io
import json
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch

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

    def test_crop_requires_visible_assertion_and_excludes_private_text(self):
        scene = {'crop': {'first': 'Example', 'last': '^Done'}, 'expect': {'before': 'Example\nDone'}}
        frame = Image.new('RGB', (60, 40))

        def crop(lines):
            return render.crop(frame, lines, (5, 10), scene, 'before')

        self.assertEqual(crop(['/home/demo', 'Example', 'Done', 'clock']).size, (60, 20))
        for private in ('/home/demo', 'offline-visual-fixture'):
            with self.subTest(private=private), self.assertRaisesRegex(ValueError, 'private data'):
                crop(['Example', 'Done ' + private])
        with self.assertRaisesRegex(ValueError, 'not visible'):
            crop(['Example', 'missing'])
        with self.assertRaisesRegex(ValueError, 'outside the crop'):
            crop(['Example', 'unrelated', 'Done'])

    def test_stability_checks_both_evidence_and_pixels(self):
        frame = Image.new('RGB', (30, 30))
        for repeat in ((frame, {'version': 'changed'}), (Image.new('RGB', frame.size, 'red'), {})):
            with patch.object(render, 'snapshot', side_effect=[(frame, {}), repeat]):
                with self.assertRaisesRegex(ValueError, 'Unstable'):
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
            with patch.object(releases.subprocess, 'check_output', return_value=json.dumps(info | change)):
                with self.assertRaises(ValueError):
                    releases.published('v1.2.0', None)


if __name__ == '__main__':
    unittest.main()

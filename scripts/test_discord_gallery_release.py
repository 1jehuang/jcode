"""Offline publication-to-late-review tests. All HTTP endpoints are fakes."""
from email import policy
from email.parser import BytesParser
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import discord_gallery
import discord_gallery_message as gallery
import post_discord_release as posts
import refresh_discord_gallery as refresh


TAG = 'v87.6.5'
HOOK = '123456789012345678'
MID = '234567890123456789'
WEBHOOK = f'https://discord.com/api/webhooks/{HOOK}/SECRET'
ARGS = dict(repository=posts.SOURCE_REPOSITORY, token='github', webhook_url=WEBHOOK)
CARDS = [dict(slug=slug, title=slug.title(), description='Before and after', sha256='a' * 64)
         for slug in ('picker', 'queue')]


def release(tag=TAG):
    return dict(id=45, tag_name=tag, body='- Changes', draft=False, prerelease=False,
                published_at='2026-01-01T00:00:00Z',
                html_url=f'https://github.com/{posts.SOURCE_REPOSITORY}/releases/tag/{tag}')


class GalleryTests(unittest.TestCase):
    def setUp(self):
        self.source = release()
        self.message = dict(id=MID, webhook_id=HOOK)
        self.catalog = self.enterContext(patch.object(discord_gallery, 'catalog', return_value={}))
        self.github = self.enterContext(patch.object(posts, 'github_request', side_effect=self.github_request))
        self.http = self.enterContext(patch.object(posts.urllib.request, 'urlopen', side_effect=self.discord))
        self.enterContext(patch.object(posts, 'load_announcement_parts', return_value=None))
        self.enterContext(patch('sys.stdout', new_callable=io.StringIO))
        self.methods = []

    def github_request(self, url, *, token, method='GET', payload=None):
        self.assertEqual(token, 'github')
        if method == 'PATCH':
            self.source.update(payload)
        if url.endswith('/releases?per_page=100'):
            return [self.source]
        return dict(self.source)

    def discord(self, req, timeout):
        method = req.get_method()
        self.methods.append(method)
        self.assertIsNone(req.get_header('Authorization'))
        if method == 'POST':
            self.assertIn(':pending -->', self.source['body'])
            self.assertEqual(req.full_url, WEBHOOK + '?wait=true')
            mime = req.get_header('Content-type')
            if mime.startswith('multipart/'):
                raw = f'Content-Type: {mime}\r\n\r\n'.encode() + req.data
                data, file = BytesParser(policy=policy.default).parsebytes(raw).iter_parts()
                self.file = file.get_payload(decode=True)
                self.message.update(json.loads(data.get_payload(decode=True)))
            else:
                self.message.update(json.loads(req.data))
        else:
            self.assertEqual(req.full_url, f'{WEBHOOK}/messages/{MID}')
            if method == 'PATCH':
                self.edited = json.loads(req.data)
                self.message.update(self.edited)
        return io.BytesIO(json.dumps(self.message).encode())

    def test_matching_comparisons_share_custom_multipart_post_and_receipt(self):
        self.catalog.return_value = {'jcode': {TAG: CARDS, 'v87.6.4': CARDS[:1]}, 'desktop': {TAG: CARDS[:1]}}
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'local.png'
            path.write_bytes(b'custom comparison')
            posts.load_announcement_parts.return_value = [(f'# jcode {TAG}: Changes', [path])]
            self.assertEqual(posts.announce_release(tag=TAG, **ARGS), MID)
            self.assertIsNone(posts.announce_release(tag=TAG, **ARGS))
        self.assertEqual(self.file, b'custom comparison')
        self.assertEqual(self.message['allowed_mentions'], {'parse': []})
        self.assertEqual([e['title'] for e in self.message['embeds']], ['Picker', 'Queue'])
        self.assertEqual(self.message['embeds'][0]['url'], f'https://jcode.sh/releases#visual-{TAG}-picker')
        self.assertIn(f'/discord/jcode/{TAG}/queue.png?v=', self.message['embeds'][1]['image']['url'])
        self.assertIn(gallery.receipt('jcode', TAG, MID, self.message['content']), self.source['body'])
        self.assertEqual(refresh.refresh(tag=TAG, **ARGS), 0)
        self.assertEqual(self.methods, ['POST', 'GET'])

    def test_late_images_patch_once_without_replacing_text_files_or_unrelated_embeds(self):
        self.catalog.return_value = {'desktop': {TAG: CARDS}, 'jcode': {'v87.6.4': CARDS}}
        posts.announce_release(tag=TAG, **ARGS)
        self.assertNotIn('embeds', self.message)
        self.assertEqual(refresh.refresh(**ARGS), 0)
        self.assertEqual(self.methods, ['POST'])
        other = {'type': 'rich', 'title': 'Manual link'}
        self.message.update(attachments=[{'id': '17'}], embeds=[other])
        self.catalog.return_value = {'jcode': {TAG: CARDS}}
        self.github.reset_mock()
        self.assertEqual(refresh.refresh(**ARGS), 1)
        self.assertEqual(self.edited, {'embeds': [other, *posts.release_embeds('jcode', TAG)],
                                       'allowed_mentions': {'parse': []}})
        self.message['embeds'][1]['image'].update(width=56, proxy_url='https://proxy.invalid')
        self.assertEqual(refresh.refresh(tag=TAG, **ARGS), 0)
        self.assertEqual(self.methods, ['POST', 'GET', 'PATCH', 'GET'])
        self.assertTrue(all('method' not in c.kwargs for c in self.github.call_args_list))

    def test_no_index_lookup_or_gallery_receipt_for_preview_selfdev_or_prerelease(self):
        for tag in ('v1.0.0-preview.99', 'selfdev-linux-' + 'a' * 40, TAG):
            self.source = release(tag) | {'prerelease': True, 'name': 'v1.2.3-dev'}
            posts.announce_release(tag=tag, **ARGS)
            self.assertNotIn(gallery.RECEIPT, self.source['body'])
        self.catalog.assert_not_called()

    def test_wrong_identity_or_invalid_webhook_stops_before_pending_or_post(self):
        for changes in ({'tag_name': 'v87.6.4'}, {'html_url': 'https://other'}, {'published_at': None}):
            with patch.dict(self.source, changes), self.assertRaises(RuntimeError):
                posts.announce_release(tag=TAG, **ARGS)
        with self.assertRaises(ValueError):
            posts.announce_release(tag=TAG, **(ARGS | {'webhook_url': WEBHOOK.replace('https:', 'http:')}))
        self.assertNotIn('pending', self.source['body'])
        self.http.assert_not_called()
        self.catalog.assert_not_called()

    def test_legacy_duplicate_pending_or_wrong_receipts_never_edit(self):
        posts.announce_release(tag=TAG, **ARGS)
        self.catalog.return_value = {'jcode': {TAG: CARDS}}
        original = self.source['body']
        self.source['body'] = original.split(gallery.RECEIPT)[0]
        self.assertEqual(refresh.refresh(tag=TAG, **ARGS), 0)
        for invalid in (original * 2, original.replace('gallery:jcode:', 'gallery:desktop:'),
                        original.replace(f'sent:{MID}', 'pending'), original.replace(MID, MID + '/'),
                        original + posts.multipart_marker(TAG, 'old', 2, 'sent:123')):
            self.source['body'] = invalid
            with self.assertRaises(ValueError):
                refresh.refresh(tag=TAG, **ARGS)
        self.assertEqual(self.methods, ['POST'])

    def test_wrong_release_message_webhook_or_modified_content_fails_closed(self):
        posts.announce_release(tag=TAG, **ARGS)
        self.catalog.return_value = {'jcode': {TAG: CARDS}}
        for args in (dict(repository='other/repo'), dict(tag='v1.2.3-beta'), dict(tag='v1.2.3'),
                     dict(webhook_url=WEBHOOK.replace('discord.com', 'discord.com.invalid')),
                     dict(webhook_url=WEBHOOK + '/messages/123')):
            with self.assertRaises(ValueError):
                refresh.refresh(**(ARGS | {'tag': TAG} | args))
        for changes in ({'draft': True}, {'prerelease': True}, {'published_at': None}, {'html_url': 'other'}):
            with patch.dict(self.source, changes), self.assertRaises(ValueError):
                refresh.refresh(tag=TAG, **ARGS)
        self.assertEqual(self.methods, ['POST'])
        for changes in ({'id': 'other'}, {'webhook_id': 'other'}, {'content': f'## {TAG}\nChanged'},
                        {'embeds': [{'title': 'manual'}] * 9}):
            with patch.dict(self.message, changes), self.assertRaises(ValueError):
                refresh.refresh(tag=TAG, **ARGS)
        self.assertEqual(self.methods, ['POST'] + ['GET'] * 4)

    def test_scheduler_ignores_historical_and_prerelease_records_and_bounds_discord_reads(self):
        posts.announce_release(tag=TAG, **ARGS)
        page = [release(), self.source | {'prerelease': True}]
        versions = [f'v87.6.{n}' for n in range(10, 3, -1)]
        for version in versions:
            page.append(release(version) | {'body': self.source['body'].replace(TAG, version)})
        self.github.side_effect = [page]
        self.catalog.return_value = {'jcode': {v: CARDS for v in versions}}
        with (patch.object(gallery, 'refresh_message', side_effect=[ValueError(WEBHOOK), True, False, False, False]) as edit,
              patch('sys.stderr', new_callable=io.StringIO) as stderr):
            self.assertEqual(refresh.refresh(**ARGS), 1)
            self.assertNotIn('SECRET', stderr.getvalue())
        self.assertEqual(edit.call_count, 5)
        self.assertIn('v87.6.10', edit.call_args_list[0].kwargs['embeds'][0]['url'])

    def test_gallery_workflow_is_read_only_and_never_invokes_announcement(self):
        text = (Path(__file__).resolve().parents[1] / '.github/workflows/discord-gallery.yml').read_text()
        for expected in ('schedule:', 'workflow_dispatch:', 'contents: read', 'persist-credentials: false',
                         "github.repository == '1jehuang/jcode'", 'refs/heads/master', 'refresh_discord_gallery.py'):
            self.assertIn(expected, text)
        self.assertNotIn('post_discord_release.py', text)
        self.assertNotIn('contents: write', text)


if __name__ == '__main__':
    unittest.main()

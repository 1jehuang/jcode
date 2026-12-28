"""Update reviewed comparison embeds only. No creation or GitHub writes."""
import os
import re
import sys
import urllib.error

import discord_gallery_message as gallery
import post_discord_release as posts


def refresh_one(release, version, embeds, webhook_url):
    body = release['body']
    delivery = gallery.read_receipt(body, 'jcode', version)
    message_id, digest = delivery
    if (body.splitlines().count(posts.announcement_marker(version)) != 1
            or posts.delivery_records(body, version) != [(digest, '1', f'sent:{message_id}')]):
        raise ValueError('Expected one acknowledged Discord delivery')
    heading = re.compile(r'^(?:# jcode |## )' + re.escape(version) + r'(?=$|[\s:])')
    link = f"<{release['html_url']}>"
    return gallery.refresh_message(webhook_url=webhook_url, delivery=delivery, embeds=embeds,
                                   matches=lambda text: heading.match(text) or link in text)


def refresh(*, repository, token, webhook_url, tag=''):
    if repository != posts.SOURCE_REPOSITORY or (tag and not posts.STABLE_TAG.fullmatch(tag)):
        raise ValueError('Expected the canonical repository and a stable CLI tag')
    if tag:
        releases = [posts.fetch_release(repository=repository, tag=tag, token=token)]
    else:
        # Self-dev builds share this feed. Bound each tick to one page and the
        # five most recent opted-in stable releases with published comparisons.
        releases = posts.github_request(f'https://api.github.com/repos/{repository}/releases?per_page=100',
                                        token=token)
        if not isinstance(releases, list):
            raise ValueError('Expected a GitHub releases page')
    checked = updated = 0
    for release in releases:
        version = tag or release['tag_name']
        if not posts.is_public_stable(release, repository, version):
            if tag:
                raise ValueError('Not the requested public stable release')
            continue
        if gallery.RECEIPT not in (release.get('body') or ''):
            continue
        embeds = posts.release_embeds('jcode', version)
        if not embeds:
            continue
        try:
            updated += refresh_one(release, version, embeds, webhook_url)
        except (ValueError, urllib.error.HTTPError) as error:
            # A deleted or manually edited post shouldn't starve the rest.
            if tag or (isinstance(error, urllib.error.HTTPError) and error.code != 404):
                raise
            print(f'::warning::Skipped {version} gallery ({type(error).__name__})', file=sys.stderr)
        checked += 1
        if checked == 5:
            break
    return updated


if __name__ == '__main__':
    try:
        count = refresh(repository=os.environ['GITHUB_REPOSITORY'], token=os.environ['GH_TOKEN'],
                        webhook_url=os.environ['DISCORD_RELEASE_WEBHOOK'], tag=os.getenv('RELEASE_TAG', ''))
        print(f'Updated {count} Discord comparison galleries.')
    except Exception as error:
        # Transport exceptions may contain the private webhook URL.
        print(f'Gallery refresh failed ({type(error).__name__}). No new messages posted.', file=sys.stderr)
        sys.exit(1)

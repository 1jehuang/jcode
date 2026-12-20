"""Read reviewed jcode.sh comparison cards. Shared by the three release bots.

Only the public index is fetched, never a URL from the index or release notes.
One short-lived release command (or watcher tick) shares a single read.
"""
from functools import lru_cache
import http.client
import json
import re
import sys


HOST = 'jcode.sh'
INDEX = '/release-visuals/discord.json'
INDEX_LIMIT = 2 * 1024 * 1024
PAGES = {'jcode': '/releases', 'desktop': '/desktop/updates', 'mobile': '/mobile/updates'}


@lru_cache(maxsize=1)
def catalog():
    """Public images can arrive late. An unavailable gallery must not block a release."""
    conn = http.client.HTTPSConnection(HOST, timeout=5)
    try:
        conn.request('GET', INDEX, headers={'Accept': 'application/json', 'User-Agent': 'jcode-release-bot'})
        response = conn.getresponse()
        if response.status != 200:
            raise ValueError('Unavailable index')
        data = response.read(INDEX_LIMIT + 1)
        if len(data) > INDEX_LIMIT:
            raise ValueError('Oversized index')
        index = json.loads(data)
        if not isinstance(index, dict) or index.get('schema') != 1 or not isinstance(index.get('releases'), dict):
            raise ValueError('Unexpected index format')
        return index['releases']
    except (OSError, http.client.HTTPException, ValueError, RecursionError):
        print('Release visual index unavailable. Skipping gallery images this run.', file=sys.stderr)
        return {}
    finally:
        conn.close()


def validate_cards(cards):
    """The same metadata is also used for reviewed, locally rendered attachments."""
    if not isinstance(cards, list) or not 1 <= len(cards) <= 10:
        raise ValueError('Expected 1 to 10 comparison cards')
    seen = set()
    for card in cards:
        if (not isinstance(card, dict) or set(card) != {'slug', 'title', 'description', 'sha256'}
                or not all(isinstance(v, str) and v.strip() for v in card.values())
                or not re.fullmatch('[a-z0-9]+(?:-[a-z0-9]+)*', card['slug']) or len(card['slug']) > 100
                or card['slug'] in seen or not re.fullmatch('[0-9a-f]{64}', card['sha256'])):
            raise ValueError('Invalid or duplicate comparison card')
        seen.add(card['slug'])
        # At most 5400 UTF-16 units across ten embeds (Discord limit 6000).
        for key, limit in (('title', 160), ('description', 380)):
            text = card[key]
            if (len(text.encode('utf-16-le')) > limit * 2
                    or re.search(r'[\x00-\x1f@<>]|://|\]\(', text)):
                raise ValueError('Expected short, plain-text comparison copy')


def release_embeds(product, release):
    """Return all cards for this exact stable tag or public TestFlight build, or none."""
    pattern = r'build-[0-9]+' if product == 'mobile' else r'v[0-9]+\.[0-9]+\.[0-9]+'
    if product not in PAGES or not re.fullmatch(pattern, release):
        return []
    versions = catalog().get(product)
    if not isinstance(versions, dict) or release not in versions:
        return []
    cards = versions[release]
    try:
        validate_cards(cards)
    except ValueError:
        print('Invalid comparison metadata. Skipping gallery images this run.', file=sys.stderr)
        return []
    prefix = '' if product == 'jcode' else product + '-'
    root = f'https://{HOST}/release-visuals/discord/{product}/{release}'
    return [{
        'title': card['title'], 'description': card['description'],
        'url': f"https://{HOST}{PAGES[product]}#visual-{prefix}{release}-{card['slug']}",
        'image': {'url': f"{root}/{card['slug']}.png?v={card['sha256'][:16]}"},
    } for card in cards]

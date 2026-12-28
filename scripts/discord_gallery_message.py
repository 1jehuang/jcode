"""A delivered stable announcement can opt in to later, embed-only edits."""
import hashlib
import json
import re
import urllib.parse
import urllib.request


RECEIPT = '<!-- jcode-discord-gallery:'
SNOWFLAKE = r'[1-9][0-9]{16,19}'


def content_digest(content):
    # Keep the CLI's existing single-message delivery digest format.
    return hashlib.sha256(json.dumps([content], ensure_ascii=True).encode()).hexdigest()


def receipt(product, tag, message_id, content):
    if not re.fullmatch(SNOWFLAKE, message_id):
        return ''  # Never put arbitrary webhook response text in the release.
    return f'{RECEIPT}{product}:{tag}:{message_id}:{content_digest(content)} -->\n'


def read_receipt(body, product, tag):
    if RECEIPT not in body:
        return None  # A historical announcement marker is not an opt-in.
    prefix = re.escape(f'{RECEIPT}{product}:{tag}:')
    match = re.search(rf'^{prefix}({SNOWFLAKE}):([0-9a-f]{{64}}) -->\r?$', body, re.M)
    if not match or body.count(RECEIPT) != 1:
        raise ValueError('Ambiguous or invalid Discord gallery receipt')
    return match.groups()


def validated_webhook(url):
    match = re.fullmatch(r'https://discord(?:app)?\.com/api(?:/v[0-9]+)?/webhooks/'
                         r'([1-9][0-9]{0,19})/[A-Za-z0-9_-]+/?(?:\?[^#\s]*)?', url)
    if not match:
        raise ValueError('Invalid Discord release webhook')
    return urllib.parse.urlsplit(url), match[1]


def refresh_message(*, webhook_url, delivery, embeds, matches, before_edit=None):
    """Only edit our receipt's message. Never clear images on an unavailable index."""
    if not embeds:
        return False
    message_id, digest = delivery
    parts, webhook_id = validated_webhook(webhook_url)
    thread = urllib.parse.parse_qs(parts.query, keep_blank_values=True).get('thread_id', [])
    if (not re.fullmatch(SNOWFLAKE, message_id) or len(thread) > 1
            or (thread and not re.fullmatch(SNOWFLAKE, thread[0]))):
        raise ValueError('Invalid Discord message or thread ID')
    endpoint = parts._replace(path=f"{parts.path.rstrip('/')}/messages/{message_id}",
                              query=urllib.parse.urlencode({'thread_id': thread}, doseq=True)).geturl()

    def request(payload=None):
        req = urllib.request.Request(endpoint, method='GET' if payload is None else 'PATCH',
                                     data=None if payload is None else json.dumps(payload).encode(),
                                     headers={'Content-Type': 'application/json', 'User-Agent': 'jcode-release-bot'})
        with urllib.request.urlopen(req, timeout=30) as response:
            message = json.load(response)
        content = message.get('content')
        if (message.get('id') != message_id or message.get('webhook_id') != webhook_id
                or not isinstance(content, str) or content_digest(content) != digest or not matches(content)):
            raise ValueError('Discord message does not match the delivered announcement')
        return message.get('embeds', [])

    previous = request()
    # Discord decorates submitted cards with proxy URLs, dimensions and type.
    # Preserve unrelated rich embeds. Automatic link previews are not writable.
    root = embeds[0]['image']['url'].rsplit('/', 1)[0] + '/'
    retained, existing = [], []
    for item in previous:
        if item.get('type', 'rich') != 'rich':
            continue
        image = item.get('image', {}).get('url', '')
        if image.startswith(root):
            existing.append({'title': item.get('title'), 'description': item.get('description'),
                             'url': item.get('url'), 'image': {'url': image}})
        else:
            retained.append(item)
    if existing == embeds:
        return False
    if len(retained) + len(embeds) > 10:
        raise ValueError('Not enough room for all reviewed comparisons')
    if before_edit is not None:
        before_edit()
        # Desktop download verification can take minutes. Recheck the target.
        if request() != previous:
            raise ValueError('Discord embeds changed during verification')
    # Omit content, flags and attachments entirely so Discord preserves them.
    request({'embeds': retained + embeds, 'allowed_mentions': {'parse': []}})
    return True

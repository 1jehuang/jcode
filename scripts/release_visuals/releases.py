"""Fetch a published, digest-verified Linux release. Never install or launch its wrapper."""
from functools import lru_cache
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile

REPO = '1jehuang/jcode'
ASSET = 'jcode-linux-x86_64.tar.gz'


def digest(path):
    with path.open('rb') as f:
        return 'sha256:' + hashlib.file_digest(f, 'sha256').hexdigest()


def unpack(archive, target, expected):
    if digest(archive) != expected:
        raise ValueError(f'GitHub digest mismatch: {archive}')
    with tarfile.open(archive) as package:
        binaries = [m for m in package if m.isfile() and m.name in ('jcode-linux-x86_64.bin', 'jcode')]
        if len(binaries) != 1:
            raise ValueError(f'Expected one jcode binary in {archive}')
        with package.extractfile(binaries[0]) as src, target.open('xb') as out:
            shutil.copyfileobj(src, out)
    target.chmod(0o700)


@lru_cache(maxsize=None)
def published(version, cache):
    info = json.loads(subprocess.check_output([
        'gh', 'release', 'view', version, '-R', REPO, '--json', 'assets,isDraft,isPrerelease,tagName',
    ], timeout=45))
    if info['isDraft'] or info['isPrerelease'] or info['tagName'] != version:
        raise ValueError(f'Not a stable release: {version}')
    asset = next((a for a in info['assets'] if a['name'] == ASSET), None)
    if not asset or not asset.get('digest'):
        raise ValueError(f'{version} has no verifiable {ASSET}')
    folder = cache / version
    folder.mkdir(parents=True, exist_ok=True)
    archive = folder / ASSET
    # Recheck cached archives against GitHub, not an adjacent mutable checksum.
    with tempfile.TemporaryDirectory(dir=folder) as tmp:
        staging = Path(tmp)
        if not archive.exists():
            subprocess.run(['gh', 'release', 'download', version, '-R', REPO, '--pattern', ASSET,
                            '--dir', staging], check=True, timeout=240)
            archive = staging / ASSET
        unpack(archive, staging / 'jcode', asset['digest'])
        if archive.parent == staging:
            archive.replace(folder / ASSET)
        return (staging / 'jcode').replace(folder / 'jcode')

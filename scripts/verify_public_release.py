#!/usr/bin/env python3
"""Verify a public release's complete asset set, provenance and downloaded hashes.

Uses authenticated gh CLI access. Never executes or extracts downloaded binaries.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time

PLATFORMS = ("linux-x86_64", "linux-aarch64", "macos-aarch64", "macos-x86_64",
             "windows-x86_64", "windows-aarch64", "freebsd-x86_64")
REQUIRED = {f"jcode-{platform}.tar.gz" for platform in PLATFORMS} | {
    "jcode-windows-x86_64.exe", "jcode-windows-aarch64.exe",
    "SHA256SUMS", "release-provenance.json",
}
FREEBSD = "jcode-freebsd-x86_64.tar.gz"
REFRESHING = {FREEBSD, "SHA256SUMS"}
ATTEMPTS = 3


class SnapshotLag(ValueError):
    """Assets changed during download or an async publication is still settling."""


def check_difference(difference, transient, message):
    if difference:
        error = SnapshotLag if difference <= transient else ValueError
        raise error(f"{message}: {sorted(difference)}")


def required_assets(allow_missing=()):
    """Required asset names, minus platforms that publish asynchronously."""
    unknown = set(allow_missing) - set(PLATFORMS)
    if unknown:
        raise ValueError(f"Unknown platforms: {sorted(unknown)}")
    skipped = set()
    for platform in allow_missing:
        skipped |= {f"jcode-{platform}.tar.gz", f"jcode-{platform}.exe"}
    return REQUIRED - skipped


def verify_metadata(metadata, tag, allow_draft=False, allow_missing=()):
    if (metadata.get("tag_name") != tag or type(metadata.get("draft")) is not bool
            or (metadata["draft"] and not allow_draft)):
        raise ValueError("Release must be public and match the requested tag")
    if metadata.get("prerelease") is not False:
        raise ValueError("Official release must not be a prerelease")
    assets = metadata.get("assets", [])
    names = [asset.get("name") for asset in assets]
    if any(not isinstance(name, str) for name in names) or len(names) != len(set(names)):
        raise ValueError("Invalid or duplicate release asset names")
    check_difference(required_assets(allow_missing) - set(names), REFRESHING,
                     "Missing required release assets")
    for asset in assets:
        if asset["name"] in REFRESHING and asset.get("state") in ("new", "starter", "open"):
            raise SnapshotLag(f"Upload in progress: {asset['name']}")
        if (Path(asset["name"]).name != asset["name"] or asset["name"] in {".", ".."}
                or "\\" in asset["name"] or asset.get("state") != "uploaded"
                or type(asset.get("size")) is not int or asset["size"] <= 0):
            raise ValueError("Release has unsafe, incomplete or empty assets")
    return set(names)


def verify_downloads(directory, names, tag, expected_sha, allow_missing=()):
    directory = Path(directory)
    pending = REQUIRED - required_assets(allow_missing)
    # gh resolves its own release snapshot, not necessarily the one we read.
    check_difference(names ^ {p.name for p in directory.iterdir()}, REFRESHING | pending,
                     "Missing or unsafe downloaded asset or unexpected file")
    for name in names:
        path = directory / name
        if not path.is_file() or path.is_symlink() or path.stat().st_size == 0:
            raise ValueError(f"Missing or unsafe downloaded asset: {name}")
    checksums = {}
    for line in (directory / "SHA256SUMS").read_text().splitlines():
        match = re.fullmatch(r"([0-9a-fA-F]{64}) [ *]([^/\\]+)", line)
        if not match or match[2] in checksums:
            raise ValueError("Malformed or duplicate checksum entry")
        checksums[match[2]] = match[1].lower()
    # Only explicitly pending CI platforms may lack their checksum. Never
    # report or retain such an asset as verified, or ignore an extra entry.
    expected = names - {"SHA256SUMS"}
    expected -= pending - checksums.keys()
    check_difference(expected ^ checksums.keys(), {FREEBSD} | pending,
                     "Checksum manifest must cover exactly the published assets")
    for name in expected:
        with (directory / name).open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        if digest != checksums[name]:
            raise ValueError(f"Checksum mismatch: {name}")
    provenance = json.loads((directory / "release-provenance.json").read_text())
    if (provenance.get("tag") != tag or provenance.get("tag_commit") != expected_sha
            or provenance.get("repair") != "none"
            or provenance.get("eligibility_policy") != "exact-sha-main-ci"):
        raise ValueError("Release provenance does not match the validated unpatched commit")
    return expected | {"SHA256SUMS"}


def fetch_release_metadata(repo, tag, allow_draft=False):
    """Return release metadata for `tag`.

    GitHub's `releases/tags/{tag}` endpoint only resolves published releases
    and returns 404 for drafts, so staged-draft verification must search the
    authenticated release list instead.
    """
    if not allow_draft:
        return json.loads(subprocess.check_output(
            ["gh", "api", f"repos/{repo}/releases/tags/{tag}"]))
    page = 1
    while True:
        releases = json.loads(subprocess.check_output(
            ["gh", "api", f"repos/{repo}/releases?per_page=100&page={page}"]))
        matches = [release for release in releases if release.get("tag_name") == tag]
        if len(matches) > 1:
            raise ValueError(f"Multiple releases claim tag {tag}")
        if matches:
            return matches[0]
        if len(releases) < 100:
            raise ValueError(f"No release found for tag {tag}")
        page += 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tag")
    parser.add_argument("--repo", default="1jehuang/jcode")
    parser.add_argument("--sha", required=True, help="Validated exact tag commit")
    parser.add_argument("--allow-draft", action="store_true",
                        help="Validate staged draft assets before publication")
    parser.add_argument("--allow-missing", action="append", default=[], choices=PLATFORMS,
                        help="Platform whose asset may still be pending (async publish)")
    parser.add_argument("--directory", help="Keep downloads in this new directory")
    args = parser.parse_args()
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", args.tag):
        parser.error("tag must be vMAJOR.MINOR.PATCH")
    if not re.fullmatch(r"[0-9a-f]{40}", args.sha):
        parser.error("sha must be a full lowercase commit SHA")
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*/[A-Za-z0-9][A-Za-z0-9_.-]*", args.repo):
        parser.error("repo must be OWNER/REPO")

    def snapshot():
        metadata = fetch_release_metadata(args.repo, args.tag, allow_draft=args.allow_draft)
        verify_metadata(metadata, args.tag, args.allow_draft, args.allow_missing)
        # A --clobber upload can replace SHA256SUMS without changing names.
        # Ignore ordering and volatile fields such as download_count.
        assets = {a["name"]: (a.get("id"), a.get("digest"), a["size"])
                  for a in metadata["assets"]}
        return metadata.get("id"), metadata["draft"], assets

    destination = Path(args.directory) if args.directory else None
    if destination:
        destination.mkdir(parents=True, exist_ok=False)
    for attempt in range(1, ATTEMPTS + 1):
        try:
            before = snapshot()
            with tempfile.TemporaryDirectory(dir=destination or os.environ.get("JCODE_SCRATCH_DIR")) as tmp:
                result = subprocess.run(["gh", "release", "download", args.tag,
                                         "--repo", args.repo, "--dir", tmp], check=False)
                # A replacement may also make gh fail mid-download. Retry only
                # if the release changed, otherwise propagate that failure.
                if snapshot() != before:
                    raise SnapshotLag("Release assets changed during download")
                result.check_returncode()
                _, draft, assets = before
                verified = verify_downloads(tmp, set(assets), args.tag, args.sha, args.allow_missing)
                if destination:
                    for name in verified:
                        (Path(tmp) / name).rename(destination / name)
                state = "draft" if draft else "public"
                print(f"VERIFIED: {args.tag}, {len(verified)} {state} assets, exact provenance and SHA256 hashes")
                return
        except SnapshotLag:
            if attempt == ATTEMPTS:
                raise
            time.sleep(2 * attempt)


if __name__ == "__main__":
    main()

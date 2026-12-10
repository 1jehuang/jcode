#!/usr/bin/env bash
# Read-only. Called from the reviewed workflow checkout, never from the build tree.
set -euo pipefail
[[ $SHA =~ ^[0-9a-f]{40}$ ]]
tag=selfdev-$SHA
if git show-ref --verify --quiet "refs/tags/$tag"; then
  [[ $(git rev-parse "refs/tags/$tag^{commit}") == "$SHA" ]]
fi
err=$(mktemp)
trap 'rm -f "$err"' EXIT
if ! release=$(gh release view "$tag" --json tagName,targetCommitish,isPrerelease,isDraft,assets 2>"$err"); then
  if [[ $(cat "$err") == 'release not found' ]]; then echo missing; exit 0; fi
  cat "$err" >&2; exit 1
fi
jq -e --arg tag "$tag" --arg sha "$SHA" '.tagName == $tag and .targetCommitish == $sha and .isPrerelease == true' <<<"$release" >/dev/null
if jq -e '.isDraft == true' <<<"$release" >/dev/null; then echo draft; exit 0; fi
[[ $(git rev-parse "refs/tags/$tag^{commit}") == "$SHA" ]]
jq -e '.isDraft == false and ([.assets[] | select(.state == "uploaded" and .size > 0) | .name] | sort) == ["SHA256SUMS", "jcode-linux-x86_64.tar.gz", "jcode-macos-aarch64.tar.gz"]' <<<"$release" >/dev/null
echo complete

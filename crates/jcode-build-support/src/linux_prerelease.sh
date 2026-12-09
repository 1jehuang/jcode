# Embedded by the build hook. Only send the SHA and explicitly supplied public highlights.
set -eu
sha=$1
eligible() {
    [ "$(git config --bool jcode.linuxPrerelease)" = true ] &&
    [ "$(git symbolic-ref -q HEAD)" = refs/heads/master ] &&
    [ "$(git rev-parse HEAD)" = "$sha" ] &&
    status=$(git status --porcelain=v1 --untracked-files=all --ignore-submodules=none) &&
    [ -z "$status" ]
}
eligible || exit 0
remote=$(gh api --hostname github.com repos/1jehuang/jcode/git/ref/heads/master --jq .object.sha)
[ "$remote" = "$sha" ] || exit 0
eligible || exit 0
notes=${2-}
publish() {
    if [ -f scripts/monitor_selfdev_release.py ]; then
        exec python3 scripts/monitor_selfdev_release.py "$sha" "$@"
    fi
    exec "$@"
}
if [ "${JCODE_LINUX_RELEASE_VIA_CI:-0}" != 1 ] && [ -x scripts/publish_linux_release_direct.sh ] && command -v justrust >/dev/null 2>&1; then
    publish bash scripts/publish_linux_release_direct.sh "$sha" "$notes"
fi
set -- -f "sha=$sha"
if [ -n "$notes" ]; then set -- "$@" -f "release_notes=$notes"; fi
publish gh workflow run selfdev-linux.yml --repo 1jehuang/jcode --ref master "$@"

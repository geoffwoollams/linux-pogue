#!/bin/bash
# Build what a linux-pogue release publishes into dist/<tag>/, and write downloads_linux.txt for it.
# usage: scripts/release.sh [--no-arm64] <tag>    on a clean checkout, tagged <tag>
# Then publish dist/<tag>/* as the GitHub release <tag> and commit downloads_linux.txt.
set -euo pipefail
cd "$(dirname "$0")/.."
arm64=1; [ "${1:-}" != --no-arm64 ] || { arm64=; shift; }
tag=$1 out=dist/$1
[ "$(git describe --tags --always --dirty)" = "$tag" ] || { echo "not a clean checkout of $tag" >&2; exit 1; }
[ -x upstream/pogue-overlay/update/release_deltas.py ] || { echo "upstream/pogue-overlay is too old: it has no update/release_deltas.py" >&2; exit 1; }
upstream/pogue-overlay/update/release_deltas.py --check || exit 1
# (with its symbols first: the released build then writes over it)
[ -n "${NO_UNSTRIPPED:-}" ] || scripts/build.sh --symbols $([ -n "$arm64" ] || echo --x86_64)
scripts/build.sh --test $([ -n "$arm64" ] || echo --x86_64)
# for resolving crash reports later
scripts/keep-unstripped.sh "$tag" build/symbols/linux-pogue=linux-pogue=dist/linux-pogue \
    ${arm64:+build/symbols/aarch64/linux-pogue=aarch64/linux-pogue=dist/aarch64/linux-pogue}
work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT
mkdir -p "$out" "$work/linux-pogue" "$work/source"
cp LICENSE NOTICE "$work/linux-pogue/"
scripts/licences.sh "$tag" > "$work/linux-pogue/THIRD-PARTY"
pack() { tar --owner=0 --group=0 --mtime=@0 --sort=name -cJf "$@"; }
# the source as it was built, all of it: the repository has everything but the container's packages
git archive --prefix="linux-pogue-$tag/" "$tag" | tar -C "$work/source" -xf -
echo "$tag" > "$work/source/linux-pogue-$tag/VERSION"
pack "$out/linux-pogue-source.tar.xz" -C "$work/source" "linux-pogue-$tag"
cp dist/linux-pogue "$work/linux-pogue/"
pack "$out/linux-pogue-x86_64.tar.xz" -C "$work/linux-pogue" .
[ -z "$arm64" ] || cp dist/aarch64/linux-pogue "$work/linux-pogue/"
[ -z "$arm64" ] || pack "$out/linux-pogue-aarch64.tar.xz" -C "$work/linux-pogue" .
entry() { echo "$1 $tag $(sha256sum "$out/$2" | cut -d' ' -f1) 0 https://github.com/geoffwoollams/linux-pogue/releases/download/$tag/$2"; }
{
    sed -n '1,/^# ---- entries/p' downloads_linux.txt
    echo
    entry runtime linux-pogue-x86_64.tar.xz
    [ -z "$arm64" ] || entry runtime/arm64 linux-pogue-aarch64.tar.xz
} > "$work/list"
# the deltas from the release before, SHA256SUMS, and the list's lines about what is in each .xz
upstream/pogue-overlay/update/release_deltas.py linux-pogue "$tag" "$out" linux-pogue-x86_64.tar.xz ${arm64:+linux-pogue-aarch64.tar.xz} --list "$work/list"
cp "$work/list" downloads_linux.txt
ls -l "$out"

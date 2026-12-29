#!/bin/bash
# Print the licences of everything linked into linux-pogue: a release's THIRD-PARTY. Fails if one is missing.
# usage: scripts/licences.sh TAG    after scripts/build.sh
set -euo pipefail
cd "$(dirname "$0")/.."
tag=$1
show() { printf '\n======== %s\n\n' "$1"; cat "${@:2}"; }
crates=$(docker run --rm --init --network none -u "$(id -u):$(id -g)" -e HOME=/tmp -e CARGO_HOME="$PWD/build/cargo" -v "$PWD:$PWD:ro" -w "$PWD" \
    linux-pogue-build cargo tree --locked --offline -e normal --target x86_64-unknown-linux-gnu --target aarch64-unknown-linux-gnu --prefix none -f '{p}|{l}' |
    sed 's/ (\*)$//; s/ (proc-macro)//' | sort -u | grep -v -e '^$' -e '^linux-pogue ' -e '^pogue-overlay ' -e '^pogue-controllers ' -e '^pogue-update ')
[ -n "$crates" ]

echo "What is in linux-pogue besides its own code, and the licences it comes under. linux-pogue is under the GNU General Public
License, version 3 or later (LICENSE), with an attribution that must be kept (NOTICE). The source of all of it, as it is built
here, is linux-pogue-source.tar.xz in the same release, and https://github.com/geoffwoollams/linux-pogue at $tag."
show "pogue-overlay: THIRD-PARTY.md" upstream/pogue-overlay/THIRD-PARTY.md
show "pogue-overlay: COPYING.LIB" upstream/pogue-overlay/COPYING.LIB
show "pogue-overlay: NOTICE" upstream/pogue-overlay/NOTICE
while IFS='|' read -r crate licence; do
    name=${crate% v*} number=${crate##* v}
    grep -qF "| $name | $number |" upstream/pogue-overlay/THIRD-PARTY.md && continue
    folder=upstream/crates/$name-$number
    # a choice of licences is taken as MIT where it is one of them
    case $licence in
        *MIT*) text=$(find "$folder" -maxdepth 1 -iname 'LICENSE-MIT*' | head -1)
               text=${text:-$(find "$folder" -maxdepth 1 -iname 'LICENSE*' ! -iname '*apache*' | head -1)} ;;
        Apache-2.0) text=$(find "$folder" -maxdepth 1 -iname 'LICENSE*' | head -1) ;;
        *) echo "$crate: $licence isn't known" >&2; exit 1 ;;
    esac
    [ -s "$text" ] || { echo "no licence listed for the crate $crate ($licence)" >&2; exit 1; }
    show "$name $number: ${text##*/} ($licence)" "$text"
done <<< "$crates"
docker run --rm --init --network none linux-pogue-build sh -c "cat /opt/rustup/toolchains/*/share/doc/rust/licenses/MIT.txt" | show "Rust's standard library (MIT OR Apache-2.0)" -

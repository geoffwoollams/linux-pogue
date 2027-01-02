#!/bin/bash
# Build dist/linux-pogue (x86-64) and dist/aarch64/linux-pogue (ARM64) in a container (docker/), so they run on glibc 2.35 and later.
# The source is all here (upstream.txt): only the container's own packages are downloaded, once.
# usage: scripts/build.sh [--x86_64 | --aarch64] [--test] [--symbols]    --test runs the tests in the container too
#   --symbols also leaves the program in build/symbols/ as it was before stripping, for release.sh to keep
# JOBS=4 for a computer that is busy.
set -euo pipefail
cd "$(dirname "$0")/.."
machines='x86_64 aarch64' test= symbols=
for option; do
    case $option in
        --x86_64 | --aarch64) machines=${option#--} ;;
        --test) test=1 ;;
        --symbols) symbols=1 ;;
        *) sed -n 2,6p "$0" >&2; exit 2 ;;
    esac
done
jobs=${JOBS:-$(nproc)}
version=$(cat VERSION 2>/dev/null || git describe --tags --always --dirty 2>/dev/null || echo dev)
mkdir -p dist build/cargo
if ! docker image inspect linux-pogue-build > /dev/null 2>&1 || [ docker/Dockerfile -nt build/image ]; then
    docker build -q -t linux-pogue-build docker > /dev/null && touch build/image
fi
printf '[source.crates-io]\nreplace-with = "upstream"\n[source.upstream]\ndirectory = "%s"\n' "$PWD/upstream/crates" > build/cargo/config.toml
inside() {
    docker run --rm --init --network none -u "$(id -u):$(id -g)" -e HOME=/tmp -e CARGO_HOME="$PWD/build/cargo" -e CARGO_NET_OFFLINE=true \
        -e CARGO_BUILD_JOBS="$jobs" -e CARGO_TARGET_DIR="$PWD/build/target" -e RUSTFLAGS="--remap-path-prefix=$PWD/=" -e LINUX_POGUE_VERSION="$version" ${symbols:+-e CARGO_PROFILE_RELEASE_STRIP=false} -e SLOWER="${SLOWER:-1}" \
        -e CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc -e CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER=qemu-aarch64-static \
        -v "$PWD:$PWD" -v "$PWD/upstream:$PWD/upstream:ro" -w "$PWD" linux-pogue-build bash -euo pipefail -c "$1"
}
for machine in $machines; do
    target=$machine-unknown-linux-gnu program=dist/linux-pogue
    [ "$machine" = x86_64 ] || program=dist/$machine/linux-pogue
    unstripped=${symbols:+build/symbols/${program#dist/}}
    mkdir -p "$(dirname "$program")" "$(dirname "${unstripped:-$program}")"
    inside "nice cargo build --locked --release --target $target --bins ${test:+--examples} ${symbols:+--examples}
    cp build/target/$target/release/linux-pogue ${unstripped:-$program}
    ${symbols:+$machine-linux-gnu-strip -o $program $unstripped}
    ${test:+nice cargo test --locked --release --target $target; tests/run.sh $program build/target/$target/release/examples/game}"
    ls -l "$program"
done

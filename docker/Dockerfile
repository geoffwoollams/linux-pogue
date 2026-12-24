# Build environment for linux-pogue. Ubuntu 22.04, so the program runs on glibc 2.35 and later (2022 on). Xvfb and
# QEMU are for the tests.
FROM ubuntu:22.04
ENV DEBIAN_FRONTEND=noninteractive
RUN printf 'deb [arch=arm64] http://ports.ubuntu.com/ubuntu-ports %s main universe\n' jammy jammy-updates jammy-security > /etc/apt/arm64.list \
 && dpkg --add-architecture arm64 && sed -i 's/^deb http/deb [arch=amd64] http/' /etc/apt/sources.list \
 && mv /etc/apt/arm64.list /etc/apt/sources.list.d/ \
 && apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl gcc libc6-dev gcc-aarch64-linux-gnu libc6-dev-arm64-cross libc6:arm64 libgcc-s1:arm64 \
    qemu-user-static squashfs-tools xvfb x11-utils xauth \
 && rm -rf /var/lib/apt/lists/*

ARG RUST=1.97.1
ENV RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:$PATH
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain $RUST -t aarch64-unknown-linux-gnu && chmod -R a+rX /opt

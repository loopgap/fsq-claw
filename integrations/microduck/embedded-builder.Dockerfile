FROM rust@sha256:c9155318d07341301a78b45ecdd81af2e43b8b297d64e8fd4c5e80d7735607c3 AS rust
FROM debian@sha256:acc5810124f0929ab44fc7913c0ad936b074cbd3eadf094ac120190862ba36c4
RUN --mount=type=cache,target=/var/cache/apt rm -f /etc/apt/apt.conf.d/docker-clean \
    && printf 'deb http://deb.debian.org/debian bullseye main\n' > /etc/apt/sources.list \
    && apt-get update \
    && for attempt in 1 2 3; do \
        apt-get -o Acquire::Retries=3 -o Acquire::http::Timeout=15 install -y --no-install-recommends \
            ca-certificates gcc libc6-dev make gcc-aarch64-linux-gnu libc6-dev-arm64-cross pkg-config qemu-user && break; \
        [ "$attempt" -lt 3 ] || exit 1; \
    done \
    && rm -rf /var/lib/apt/lists/*
COPY --from=rust /usr/local/rustup /usr/local/rustup
COPY --from=rust /usr/local/cargo /usr/local/cargo
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:$PATH
RUN rustup target add aarch64-unknown-linux-gnu

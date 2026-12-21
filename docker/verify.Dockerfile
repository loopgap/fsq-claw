# One verification image: modern native checks and isolated GLIBC <= 2.31 deployment SDK.
# Build from the repository root; use an isolated DOCKER_CONFIG if the host credential helper is unavailable.
# IMAGE-REF: fsq-claw-verify:20261221
# IMAGE-ID-PIN: sha256:092fdac3ad277a64066a610f088dd4a55606db67bc887ceeb5fa104411cf77dd
# The pin is updated only after the candidate image passes its real capability and deployment checks.
FROM rust:1.100.1-bookworm@sha256:e8e9a26557403bec5a37ba8b0c3f57ec0992f984ade7dee820071ab418a86b85 AS rust

FROM rust AS audit
RUN CARGO_BUILD_JOBS=4 cargo install --locked cargo-audit --version 0.22.1
RUN git init /audit-db \
 && git -C /audit-db fetch --depth=1 https://github.com/RustSec/advisory-db d0861df1eab469d3c58d6b836ce48b5766e5f217 \
 && git -C /audit-db checkout --detach FETCH_HEAD

FROM debian@sha256:acc5810124f0929ab44fc7913c0ad936b074cbd3eadf094ac120190862ba36c4 AS deploy-sdk
COPY --from=rust /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
RUN printf 'deb https://deb.debian.org/debian bullseye main\n' > /etc/apt/sources.list \
 && printf 'Acquire::Retries "2"; Acquire::http::Timeout "20"; Acquire::https::Timeout "20"; Acquire::http::Pipeline-Depth "0";\n' > /etc/apt/apt.conf.d/80-fsq-downloads \
 && apt-get update \
 && apt-get -o Acquire::Retries=3 install -y --no-install-recommends \
      gcc libc6-dev gcc-aarch64-linux-gnu libc6-dev-arm64-cross binutils \
 && dpkg-query -W > /sdk-packages.txt \
 && rm -rf /var/lib/apt/lists/*

FROM debian@sha256:734a72b3d6142a71993b4bc580ca01d8ca687f77a2c422d96a961d3376b179bc
COPY --from=rust /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
RUN printf 'Acquire::Retries "2"; Acquire::http::Timeout "20"; Acquire::https::Timeout "20"; Acquire::http::Pipeline-Depth "0";\n' > /etc/apt/apt.conf.d/80-fsq-downloads \
 && apt-get update \
 && apt-get -o Acquire::Retries=3 install -y --no-install-recommends \
      ca-certificates gcc g++ libc6-dev make pkg-config binutils file python3 \
      libglib2.0-dev libfontconfig1-dev patch wget xz-utils git ripgrep qemu-user libssl-dev patchelf \
 && rm -rf /var/lib/apt/lists/*
COPY --from=rust /usr/local/rustup /usr/local/rustup
COPY --from=rust /usr/local/cargo /usr/local/cargo
COPY --from=audit /usr/local/cargo/bin/cargo-audit /usr/local/cargo/bin/cargo-audit
COPY --from=audit /audit-db /opt/fsq-verification/advisory-db
COPY --from=deploy-sdk /usr/bin /opt/fsq-deploy-sdk/usr/bin
COPY --from=deploy-sdk /usr/lib /opt/fsq-deploy-sdk/usr/lib
COPY --from=deploy-sdk /usr/include /opt/fsq-deploy-sdk/usr/include
COPY --from=deploy-sdk /usr/aarch64-linux-gnu /opt/fsq-deploy-sdk/usr/aarch64-linux-gnu
COPY --from=deploy-sdk /lib /opt/fsq-deploy-sdk/lib
COPY --from=deploy-sdk /sdk-packages.txt /opt/fsq-deploy-sdk/packages.txt
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
    MICRODUCK_DEPLOY_SDK=/opt/fsq-deploy-sdk \
    MICRODUCK_X86_64_CC=/usr/local/bin/fsq-deploy-x86_64-cc \
    MICRODUCK_X86_64_AR=/usr/local/bin/fsq-deploy-x86_64-ar \
    MICRODUCK_X86_64_LOADER=/opt/fsq-deploy-sdk/lib/x86_64-linux-gnu/ld-linux-x86-64.so.2 \
    MICRODUCK_AARCH64_SDK=/opt/fsq-deploy-sdk \
    MICRODUCK_AARCH64_RUST_SYSROOT=/opt/fsq-deploy-rust \
    MICRODUCK_AARCH64_QEMU=qemu-aarch64
RUN rustup component add rustfmt clippy \
 && rustup toolchain install 1.99.1 --profile minimal --target aarch64-unknown-linux-gnu \
 && ln -s "$(rustc +1.99.1 --print sysroot)" /opt/fsq-deploy-rust \
 && ln -s /opt/fsq-deploy-sdk/usr/aarch64-linux-gnu/lib/ld-linux-aarch64.so.1 /lib/ld-linux-aarch64.so.1

RUN wget -qO /tmp/shellcheck.tar.xz \
      https://github.com/koalaman/shellcheck/releases/download/v0.10.0/shellcheck-v0.10.0.linux.x86_64.tar.xz \
 && echo '6c881ab0698e4e6ea235245f22832860544f17ba386442fe7e9d629f8cbedf87  /tmp/shellcheck.tar.xz' | sha256sum -c - \
 && tar -xJf /tmp/shellcheck.tar.xz -C /tmp \
 && install -m 755 /tmp/shellcheck-v0.10.0/shellcheck /usr/local/bin/shellcheck \
 && rm -rf /tmp/shellcheck.tar.xz /tmp/shellcheck-v0.10.0

COPY --from=ghcr.io/astral-sh/uv:0.13.15@sha256:9e1afff0fa28872489c48436636abdb8b81f1a7cb4ad2052e73cb28b834f0027 /uv /usr/local/bin/uv
ENV UV_PYTHON_INSTALL_DIR=/opt/fsq-python
RUN UV_HTTP_TIMEOUT=120 UV_HTTP_RETRIES=1 uv python install --no-bin 3.12.16 3.15.3 \
 && uv venv --python 3.12.16 /opt/fsq-mujoco4/venv \
 && uv pip install --no-cache --python /opt/fsq-mujoco4/venv/bin/python 'mujoco-core==4.0.0' 'numpy==2.5.5'
ENV PATH=/opt/fsq-mujoco4/venv/bin:$PATH
COPY docker/deploy-toolchain.sh /usr/local/bin/fsq-deploy-toolchain
COPY integrations/microduck/tests/test_mujoco4.py /opt/fsq-mujoco4/test_mujoco4.py
COPY docker/test-deploy-toolchain.sh /opt/fsq-test-deploy-toolchain.sh
RUN python /opt/fsq-mujoco4/test_mujoco4.py
# Keep GPUI's native linker inputs separate from the cached SDK layers.
RUN apt-get update \
 && apt-get install -y --no-install-recommends libxkbcommon-x11-dev libwayland-dev \
 && rm -rf /var/lib/apt/lists/*
RUN chmod 755 /usr/local/bin/fsq-deploy-toolchain \
 && for tool in x86_64-cc x86_64-ar aarch64-cc aarch64-ar; do \
      ln -s fsq-deploy-toolchain /usr/local/bin/fsq-deploy-$tool; done \
 && ln -s fsq-deploy-toolchain /usr/local/bin/aarch64-linux-gnu-gcc \
 && ln -s fsq-deploy-toolchain /usr/local/bin/aarch64-linux-gnu-ar \
 && ln -s /opt/fsq-verification/advisory-db /usr/local/cargo/advisory-db \
 && find /opt/fsq-deploy-sdk/usr/lib -type l -lname '/lib/*' -exec sh -ec \
      'for link do target=/opt/fsq-deploy-sdk$(readlink "$link"); test -e "$target"; ln -sfn "$(realpath --no-symlinks --relative-to="$(dirname "$link")" "$target")" "$link"; done' sh {} + \
 && mkdir -p /opt/fsq-deploy-sdk/lib64 \
 && ln -s ../lib/x86_64-linux-gnu/ld-linux-x86-64.so.2 /opt/fsq-deploy-sdk/lib64/ld-linux-x86-64.so.2 \
 && sh /opt/fsq-test-deploy-toolchain.sh \
 && mkdir -p /opt/fsq-verification \
 && dpkg-query -W > /opt/fsq-verification/packages.txt \
 && { rustc --version; cargo --version; rustfmt --version; \
      shellcheck --version; uv --version; qemu-aarch64 --version; \
      pkg-config --modversion glib-2.0 xkbcommon-x11 wayland-client; } > /opt/fsq-verification/versions.txt
# Temurin JRE 17 backs the TLA+ formal-model gate without any host Java dependency.
RUN wget -qO /tmp/jre17.tar.gz \
      https://github.com/adoptium/temurin17-binaries/releases/download/jdk-17.0.21.1%2B2/OpenJDK17U-jre_x64_linux_hotspot_17.0.21.1_2.tar.gz \
 && echo '5a092a0bc21de4c3d855480edd7945be9cfe157b38cdb84dac280511893bb009  /tmp/jre17.tar.gz' | sha256sum -c - \
 && mkdir -p /opt/fsq-jre \
 && tar -xzf /tmp/jre17.tar.gz -C /opt/fsq-jre --strip-components=1 \
 && rm -f /tmp/jre17.tar.gz \
 && /opt/fsq-jre/bin/java -version 2>&1 | grep -Fq 'openjdk version "17.0.21.1"'
ENV PATH=/opt/fsq-jre/bin:$PATH

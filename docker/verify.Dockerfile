# One verification image: modern native checks and isolated GLIBC <= 2.31 deployment SDK.
# Build from the repository root; use an isolated DOCKER_CONFIG if the host credential helper is unavailable.
# IMAGE-ID-PIN: sha256:f3044990bbc364c3472ac25b14e2eba5d52b8890d39ac26c3574a7ddbccfd779
# The pin is updated only after the candidate image passes its real capability and deployment checks.
FROM rust@sha256:c9155318d07341301a78b45ecdd81af2e43b8b297d64e8fd4c5e80d7735607c3 AS rust
FROM node@sha256:e9f565d32859f0cbfb52125eafe8be39390f24dac302dc3cdf566e8ba3ab21ee AS node

FROM rust AS audit
RUN CARGO_BUILD_JOBS=4 cargo install --locked cargo-audit --version 0.22.1 \
 && git init /audit-db \
 && git -C /audit-db fetch --depth=1 https://github.com/RustSec/advisory-db 593df8c1b5ed0bcde9dddadfeeead776fa514ff8 \
 && git -C /audit-db checkout --detach FETCH_HEAD

FROM debian@sha256:acc5810124f0929ab44fc7913c0ad936b074cbd3eadf094ac120190862ba36c4 AS deploy-sdk
COPY --from=rust /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
RUN printf 'deb https://mirrors.aliyun.com/debian bullseye main\n' > /etc/apt/sources.list \
 && printf 'Acquire::Retries "2"; Acquire::http::Timeout "20"; Acquire::https::Timeout "20"; Acquire::http::Pipeline-Depth "0";\n' > /etc/apt/apt.conf.d/80-fsq-downloads \
 && apt-get update \
 && apt-get -o Acquire::Retries=3 install -y -qq --no-install-recommends \
      gcc libc6-dev gcc-aarch64-linux-gnu libc6-dev-arm64-cross binutils \
 && dpkg-query -W > /sdk-packages.txt \
 && rm -rf /var/lib/apt/lists/*

FROM node AS gui-cache
WORKDIR /gui
COPY crates/claw-gui/package.json crates/claw-gui/package-lock.json ./
RUN npm ci --ignore-scripts --no-audit --no-fund --cache /npm-cache

FROM debian@sha256:734a72b3d6142a71993b4bc580ca01d8ca687f77a2c422d96a961d3376b179bc
COPY --from=rust /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
RUN sed -i 's|http://deb.debian.org|https://mirrors.aliyun.com|g' /etc/apt/sources.list.d/debian.sources \
 && printf 'Acquire::Retries "2"; Acquire::http::Timeout "20"; Acquire::https::Timeout "20"; Acquire::http::Pipeline-Depth "0";\n' > /etc/apt/apt.conf.d/80-fsq-downloads \
 && apt-get update \
 && apt-get -o Acquire::Retries=3 install -y -qq --no-install-recommends \
      ca-certificates gcc g++ libc6-dev make pkg-config binutils file python3 \
      patch wget xz-utils git qemu-user libssl-dev libgtk-3-dev libwebkit2gtk-4.1-dev \
      libayatana-appindicator3-dev librsvg2-dev patchelf \
 && rm -rf /var/lib/apt/lists/*
COPY --from=rust /usr/local/rustup /usr/local/rustup
COPY --from=rust /usr/local/cargo /usr/local/cargo
COPY --from=audit /usr/local/cargo/bin/cargo-audit /usr/local/cargo/bin/cargo-audit
COPY --from=audit /audit-db /opt/fsq-verification/advisory-db
COPY --from=node /usr/local/bin/node /usr/local/bin/node
COPY --from=node /usr/local/lib/node_modules /usr/local/lib/node_modules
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
RUN ln -s /usr/local/lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
 && ln -s /usr/local/lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx \
 && rustup target add aarch64-unknown-linux-gnu \
 && rustup component add rustfmt clippy \
 && ln -s "$(rustc --print sysroot)" /opt/fsq-deploy-rust \
 && ln -s /opt/fsq-deploy-sdk/usr/aarch64-linux-gnu/lib/ld-linux-aarch64.so.1 /lib/ld-linux-aarch64.so.1

RUN wget -qO /tmp/shellcheck.tar.xz \
      https://github.com/koalaman/shellcheck/releases/download/v0.10.0/shellcheck-v0.10.0.linux.x86_64.tar.xz \
 && echo '6c881ab0698e4e6ea235245f22832860544f17ba386442fe7e9d629f8cbedf87  /tmp/shellcheck.tar.xz' | sha256sum -c - \
 && tar -xJf /tmp/shellcheck.tar.xz -C /tmp \
 && install -m 755 /tmp/shellcheck-v0.10.0/shellcheck /usr/local/bin/shellcheck \
 && wget -qO /tmp/packages-microsoft-prod.deb https://packages.microsoft.com/config/debian/11/packages-microsoft-prod.deb \
 && dpkg -i /tmp/packages-microsoft-prod.deb \
 && apt-get update -qq \
 && apt-get -o Acquire::Retries=3 install -y -qq --no-install-recommends powershell=7.7.0-1.deb \
 && apt-get install -y -qq --no-install-recommends ripgrep \
 && rm -rf /var/lib/apt/lists/* /tmp/shellcheck.tar.xz /tmp/shellcheck-v0.10.0 /tmp/packages-microsoft-prod.deb

COPY --from=ghcr.io/astral-sh/uv:0.13.7@sha256:96f40d3904aad8d0bd010539001d36c8e2188b981e1334471a90c4a1d93bb490 /uv /usr/local/bin/uv
ENV UV_PYTHON_INSTALL_DIR=/opt/fsq-python
RUN UV_HTTP_TIMEOUT=120 UV_HTTP_RETRIES=1 uv python install --no-bin 3.12.16 3.15.0b1 3.15.2 \
 && uv venv --python 3.12.16 /opt/fsq-mujoco4/venv \
 && uv pip install --no-cache --python /opt/fsq-mujoco4/venv/bin/python 'mujoco-core==4.0.0' 'numpy==2.5.5'
ENV PATH=/opt/fsq-mujoco4/venv/bin:$PATH
COPY --from=gui-cache /npm-cache /opt/fsq-npm-cache
COPY docker/deploy-toolchain.sh /usr/local/bin/fsq-deploy-toolchain
COPY integrations/microduck/test_mujoco4.py /opt/fsq-mujoco4/test_mujoco4.py
COPY docker/test-deploy-toolchain.sh /opt/fsq-test-deploy-toolchain.sh
RUN python /opt/fsq-mujoco4/test_mujoco4.py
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
 && { rustc --version; cargo --version; rustfmt --version; node --version; npm --version; \
      pwsh --version; shellcheck --version; uv --version; qemu-aarch64 --version; \
      pkg-config --modversion glib-2.0 gtk+-3.0 webkit2gtk-4.1; } > /opt/fsq-verification/versions.txt
ENV npm_config_cache=/opt/fsq-npm-cache

# Radxa WSL 构建环境

本目录只放 **WSL 宿主侧脚本**，不放镜像、RSDK clone、缓存或真实密钥。

## 1. 推荐隔离

优先级从高到低：

1. 单独 WSL 发行版，例如 `radxa-build`，只装 RSDK 依赖；
2. 现有 Ubuntu 里单独用户 `radxa`，只使用 `~/radxa`；
3. 最低限度：单独目录 `~/radxa`，不碰其他项目目录。

不要用 Docker Desktop 容器跑 RSDK：

- RSDK 源码拒绝 `/.dockerenv`；
- loop / device-mapper / nspawn 在容器里容易缺设备或权限；
- 构建镜像不应依赖 Docker 的嵌套 loop。

## 2. 工作区

```text
~/radxa/
├── rsdk/                  # 固定 commit 的 RSDK
├── base/                  # B1 .img.xz + .sha256
├── work/                  # 解压/扩容后的工作镜像
├── output/                # 最终 .img + .sha256
├── image-out/             # build.sh 的 staging 输出
├── cache/                 # apt/pip/wheel 缓存
├── models/                # ONNX/RKNN 模型
├── secrets/
│   └── test-image.env     # 0600
├── logs/
└── tmp/
```

工作区必须在 WSL 的 ext4 家目录，**不能是 `/mnt/c`、`/mnt/d`**。Windows 的 `D:\Radxa\` 只做可选交接区：

- `D:\Radxa\incoming\`：浏览器下载的 B1；
- `D:\Radxa\final\`：最终烧录镜像。

## 3. 初始化

```sh
# 在 WSL 内
sudo apt-get update
sudo apt-get install -y --no-install-recommends \
  git curl ca-certificates xz-utils \
  kpartx multipath-tools util-linux parted gdisk dosfstools e2fsprogs \
  systemd-container qemu-user-static binfmt-support \
  dpkg-dev gettext-base shellcheck rsync python3 python3-venv jq

# 单独目录
install -d -m 0700 "$HOME/radxa"/{rsdk,base,work,output,image-out,cache,models,secrets,logs,tmp}

# 固定 RSDK 版本；不要用浮动 master
git clone <rsdk-repo> "$HOME/radxa/rsdk"
git -C "$HOME/radxa/rsdk" checkout <pinned-commit>

# 让 rsdk 进入 PATH；/usr/local/bin 在 sudo 后仍可见
sudo ln -sfn "$HOME/radxa/rsdk/src/bin/rsdk" /usr/local/bin/rsdk
sudo ln -sfn "$HOME/radxa/rsdk/src/bin/rsdk-chroot" /usr/local/bin/rsdk-chroot
```

## 4. 检查

```sh
deploy/radxa-zero3w/wsl/check-host.sh "$HOME/radxa"
```

检查项：

- 不是 Docker；
- 工作区是 ext4/btrfs/xfs，不是 DrvFs/9p；
- `rsdk`、`kpartx`、`dmsetup`、`systemd-nspawn`、`dpkg-deb`、`envsubst`、`jq` 存在；
- aarch64 qemu binfmt 已注册；
- 当前用户有可用的 sudo。

## 5. 构建入口

```sh
install -m 0600 /path/to/test-image.env "$HOME/radxa/secrets/test-image.env"

deploy/radxa-zero3w/image/build.sh \
  --workdir "$HOME/radxa" \
  --env "$HOME/radxa/secrets/test-image.env" \
  --out "$HOME/radxa/image-out/$(date +%Y%m%d-%H%M%S)"

deploy/radxa-zero3w/image/verify.sh \
  --out "$HOME/radxa/image-out/<timestamp>"
```

`build.sh` 只做 staging，不修改 B1 镜像。真正写入镜像的 `rsdk install` 是单独一步，见 `image/README.md`。

## 6. robotd 交叉构建

B1 的 glibc 是 2.36；在 Ubuntu 24.04 直接 `cargo build` 会引用 GLIBC_2.39，不能上板。当前 WSL 的 `radxa` 用户已安装 Rust 1.99.1 和 aarch64 target，镜像里的 payload 仍是预编译产物；修改 Rust 源码时必须用 glibc <= 2.31 的 builder 交叉构建（本机已有 Debian bullseye builder），并显式指定 aarch64 linker：

```sh
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
export CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc
cargo build --locked --release -p robotd --target aarch64-unknown-linux-gnu
```

构建后检查：

```sh
aarch64-linux-gnu-readelf -d target/aarch64-unknown-linux-gnu/release/robotd | grep NEEDED
aarch64-linux-gnu-objdump -T target/aarch64-unknown-linux-gnu/release/robotd | grep GLIBC_
```

不要捆绑旧 glibc 到 `lib/claw`；B1 使用系统 glibc，`claw` 只保留 `libgcc_s` 与 `libsqlite3`。

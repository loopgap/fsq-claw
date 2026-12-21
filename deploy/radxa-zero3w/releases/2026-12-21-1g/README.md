# 2026-12-21-1g — Radxa Zero 3W 1G + Microduck

## 产物

- 镜像：`D:/Radxa/final/fsq-test-1gb-camera-20261218-general-r5-ssh-headless-consistent.img.xz`
- 压缩：`1,551,380,940` bytes，SHA-256 `c1c24ce986c803f30f3d9abc81049bf5d78212e0073b53e55c773f101cf8a078`
- raw：`8,074,662,912` bytes，SHA-256 `877c757cdfe05f64e774532a124890192d706301d6049ee2dcb1c49a652cee67`
- 版本：`lean`，保留 Microduck/robotd、models、ONNX runtime、skills；不烘焙 tests/board

## 网盘

- 蓝奏云：<https://wwbmu.lanzoue.com/b01giko03e>
- 密码：`gufq`
- 目录结构：`README.pdf` + `fsq-r5-1g-01.zip` ... `fsq-r5-1g-20.zip` + `fsq-r5-1g-tools.zip`
- 云盘顶层共 22 项；文件名为 `fsq-r5-1g-01..20.zip`，单片约 74 MB

## 合并与校验

Windows：解压 `fsq-r5-1g-tools.zip` 到分片同目录，双击 `merge.cmd`。

macOS/Linux：

```sh
unzip fsq-r5-1g-tools.zip && sh merge.sh
```

合并脚本直接读取 zip 内条目，不逐个解压分片；合并后自动校验 SHA-256，预期：

`c1c24ce986c803f30f3d9abc81049bf5d78212e0073b53e55c773f101cf8a078`

## 验证状态

- 本地 20 片：`merge.cmd`、`merge.sh` 均实测通过，`xz -t` 通过
- 蓝奏云列表：22/22 项齐全，名称和显示大小与本地一致
- 蓝奏云直链自动下载受其 JS 验证限制，未在本机自动完成 22 个文件的全量下载复算；下载端必须按上面的合并脚本再校验一次
- 实板验证边界：板端逐字节验证对象是上一版 `77b94914…`，当前 `c1c24…` 仅安装同等 watchdog/camera 资产；整盘重刷未完成

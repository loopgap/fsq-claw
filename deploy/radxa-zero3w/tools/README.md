# Windows 刷写工具

本目录放 **只在本机使用、不进入 git** 的 Windows 工具和辅助脚本。镜像、校验文件、清单仍放在 `D:\Radxa\final\`，不要复制进仓库。

## 1. Rufus 4.16

- 本地位置：`deploy/radxa-zero3w/tools/rufus-4.16.exe`
- 大小：1,985,016 bytes
- SHA256：`8351A56C134AA6DD26A930D702CC3FD57F11EF90B17E55A8DE960D5A73D46CFC`
- 官方下载页：<https://rufus.ie/zh/>
- 官方项目：<https://github.com/pbatard/rufus>
- 许可证：GPL-3.0（以官方发布页为准）

`tools/.gitignore` 已忽略 `*.exe`；这个文件只留在本机工作区，不会出现在 `git status` 的待提交列表里。需要更新 Rufus 时，从官网下载新版本覆盖，并更新本文件的版本、大小和 SHA256。

> 不要从第三方站点下载 Rufus。下载后先用 `Get-FileHash` 记录/对照；本目录副本的 SHA256 已写在上方。

## 2. 一键校验镜像

在仓库根目录执行：

```text
python -B deploy/radxa-zero3w/tools/check-image.py --image "D:/Radxa/final/fsq-test-1gb-tools.img.xz"
```

`--image` 必须显式指定镜像路径。脚本会读取同目录、同文件名加 `.sha256` 的校验文件，比对 SHA256；不匹配直接非零退出。

当前最终镜像：1,551,380,940 bytes，SHA256 `c1c24ce986c803f30f3d9abc81049bf5d78212e0073b53e55c773f101cf8a078`。最后验证：`OK: SHA256 matches`。

## 3. 打开 Rufus 并保留校验

```text
python -B deploy/radxa-zero3w/tools/open-rufus.py --image "D:/Radxa/final/fsq-test-1gb-tools.img.xz"
```

`--image` 必须显式指定镜像路径。这个脚本只做两件事：先校验镜像，再打开 Rufus。它**不会**自动选择磁盘、不会自动点“开始”、不会格式化任何设备；写卡仍由你在 Rufus 界面里确认。

## 4. 为什么不提供自动写卡

自动写盘需要枚举物理磁盘并调用 `dd`/`Clear-Disk`，一旦盘符或磁盘编号变化就会误伤系统盘或移动硬盘。Rufus 的 GUI 会明确显示目标设备和容量，测试镜像阶段保留人工确认更安全。

## 5. 1G 网盘包

大文件放网盘时用 `package-cloud.py`；文档和构建代码留在 GitHub。输出目录只保留三类：`README.pdf`、zip 分片、工具压缩包。

```powershell
python deploy/radxa-zero3w/tools/package-cloud.py --image "D:/Radxa/final/fsq-test-1gb-camera-20261218-general-r5-ssh-headless-consistent.img.xz" --out "D:/Radxa/upload/fsq-r5-1g" --name fsq-r5-1g --parts 20
```

- 默认 90 MiB 分片；当前 1G 包固定 20 片（约 74 MB/片），留足常见 100 MB 限制余量。
- 生成 `README.pdf`、`fsq-r5-1g-01..20.zip`、`fsq-r5-1g-tools.zip`。
- 每个分片先打成 zip；合并工具直接读取 zip 内条目，不展开全部分片到磁盘。
- `tools.zip` 内含 `merge.cmd`、`merge.ps1`、`merge.sh`、`fsq-r5-1g.sha256`、manifest、tools、package.json。
- Windows：解压 tools 压缩包后双击 `merge.cmd`。
- macOS/Linux：`unzip fsq-r5-1g-tools.zip && sh merge.sh`。
- `image-parts.py` 仍保留为维护者/跨平台备用：`split`、`merge`、`verify`，带逐片和整文件校验。
- 详细流程见 [../DISTRIBUTION.md](../DISTRIBUTION.md)。

## 6. 相关文档

- [刷写指南](../FLASHING.md)
- [故障排查](../TROUBLESHOOTING.md)
- [镜像构建说明](../image/README.md)
- [WSL 环境](../wsl/README.md)

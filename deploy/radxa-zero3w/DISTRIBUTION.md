# 镜像分发、切片与云盘上传

本文只描述 **general-r5 / 1G 版本** 的本地产物和后续分发规则。当前已生成 `D:/Radxa/upload/fsq-r5-1g/` 网盘包（20 片，约 74 MB/片），已上传蓝奏云：[发布目录](https://wwbmu.lanzoue.com/b01giko03e)（密码 `gufq`）。

## 1. 当前状态

- 唯一镜像：`D:/Radxa/final/fsq-test-1gb-camera-20261218-general-r5-ssh-headless-consistent.img.xz`
- 压缩大小：1,551,380,940 bytes
- 压缩 SHA-256：`c1c24ce986c803f30f3d9abc81049bf5d78212e0073b53e55c773f101cf8a078`
- raw 大小：8,074,662,912 bytes
- raw SHA-256：`877c757cdfe05f64e774532a124890192d706301d6049ee2dcb1c49a652cee67`
- 同目录 sidecar：`.sha256`、`.manifest.json`、`.tools.txt`
- 分发状态：**已上传蓝奏云**：`https://wwbmu.lanzoue.com/b01giko03e`，密码 `gufq`；云盘目录 22 项（`README.pdf` + 20 个分片 + `fsq-r5-1g-tools.zip`）
- 2026-12-21 第二块实板（`192.168.137.86`）重刷上一版 lean final（`77b94914…`；非当前 `c1c24…` 整盘）：IMX219、Microduck、ONNX、NPU、LAN 与 preflight 通过；证据 `.sisyphus/evidence/radxa-image-20261221-new-board/`。
- 烧录边界：2026-12-20 实板已重刷 lean final，HIL 在实板通过 LAN 首启、HTTPS、Host/Gateway、蓝牙、相机采集、ONNX、NPU 推理和真实 DHCP 漂移 `.80→.97→.80`。当前 final 已切到 lean 变体（仅移除 tests/board 诊断脚本，保留 Microduck/robotd/ONNX/模型，补 `claw` RUNPATH），运行时代码未变。实板重刷并逐字节验证的是上一版 lean final（`77b94914…`）；当前 netwatch final 新增的 watchdog/camera helper 与 unit 已在 `192.168.137.86` 安装并哈希一致，整盘尚未重刷 `c1c24…`。相机近黑原因为设备外壳未开，优化曝光/增益后抓图可见，非相机故障。真实机器人运动、真实 provider 和浏览器人工交互仍未验收。
- SSH：**BOARD VERIFIED on `77b94914…` / `c1c24…` FULL REFLASH PENDING**。当前 final 的 `radxa` shadow `lastchg=20805`、`min=0`、`max=99999`，密码为 `radxa`，home 为 `/home/radxa`；QEMU 内 `radxa/radxa` 登录通过，实板 `192.168.137.86` SSH 也已通过。当前 `c1c24…` 仅通过 SSH 安装同等 watchdog/camera 资产，未整盘重刷。

镜像含测试 SSH 密码、测试 Gateway token 和固定测试 Wi-Fi profile。它不是生产固件，只能分发给受控测试环境，链接和提取码按测试人员范围管理。

## 2. 上传前必须保持完整的一组文件

| 文件 | 是否必需 | 用途 |
| --- | --- | --- |
| `*.img.xz` | 是 | 实际烧录镜像 |
| `*.img.xz.sha256` | 是 | 下载后完整性校验 |
| `*.manifest.json` | 是 | 来源、版本、测试结果和未完成边界 |
| `*.tools.txt` | 建议 | 板端调试工具清单 |
| `DISTRIBUTION.md` | 是 | 合并、校验和烧录入口 |
| `FLASHING.md` | 是 | 写卡、首启、SSH 和网络步骤 |

不要只上传 `.img.xz`。不要重新压缩已发布文件；重新压缩会改变压缩哈希，必须同时更新 sidecar 和 manifest。

## 3. 网盘与 GitHub 分工

- 网盘目录只放三类：`README.pdf`、`fsq-r5-1g-01..20.zip`、`fsq-r5-1g-tools.zip`（内含 `merge.cmd`、`merge.ps1`、`merge.sh`、`fsq-r5-1g.sha256`、manifest、tools、package.json）。
- GitHub 放**文档、构建脚本、测试代码**：`deploy/radxa-zero3w/` 下的说明、构建与验证脚本。不要把 8 GB raw 或 1.5 GB `.img.xz` 提交进仓库。
- 每个版本使用独立目录，例如 `fsq-r5-1g/`。不要覆盖上一版同名文件。
- 上传完成后先自行下载一次，按第 4 节完整校验，再把链接发给测试者。

## 4. 切片与自动合并

默认按 **90 MiB** 分片；当前 1G 包固定切成 **20 片**（约 74 MB/片），留足常见网盘 100 MB 限制余量。

生成 1G 网盘目录：

```powershell
python deploy/radxa-zero3w/tools/package-cloud.py --image "D:/Radxa/final/fsq-test-1gb-camera-20261218-general-r5-ssh-headless-consistent.img.xz" --out "D:/Radxa/upload/fsq-r5-1g" --name fsq-r5-1g --parts 20
```

输出目录只有三类：`README.pdf`、20 个 zip 分片 `fsq-r5-1g-01..20.zip`、`fsq-r5-1g-tools.zip`。每个分片 zip 内含同名分片文件；合并工具直接读取 zip，不先落盘展开全部分片。生成时先校验原镜像 SHA-256；不一致直接失败。

合并：

- Windows：解压 `fsq-r5-1g-tools.zip` 到本目录，双击 `merge.cmd`
- macOS/Linux：`unzip fsq-r5-1g-tools.zip && sh merge.sh`

合并后预期 SHA-256：

`c1c24ce986c803f30f3d9abc81049bf5d78212e0073b53e55c773f101cf8a078`

本次已实测：20 片经 `merge.cmd` 与 `merge.sh` 合并，SHA-256 均为 `c1c24…a078`；`xz -t` 通过。

## 5. 解压与烧录

镜像保持 `.img.xz` 交给 Rufus 的 DD/raw 模式，不要先解压再复制文件。若客户端不支持 `.xz`，按 [FLASHING.md](FLASHING.md) 解压为 raw 后写入，并在写完后删除临时 `.img`，避免长期保留两份 8 GB 文件。

烧录前执行：

```powershell
python -B deploy/radxa-zero3w/tools/check-image.py --image "D:/Radxa/download/fsq-r5-1g/fsq-r5-1g.img.xz"
```

## 6. 版本发布检查表

- [ ] `IMG_XZ_COUNT=1`
- [ ] `.img.xz`、`.sha256`、`.manifest.json`、`.tools.txt` 全部存在
- [ ] 网盘目录有 `README.pdf`、20 个 `fsq-r5-1g-NN.zip` 分片、`fsq-r5-1g-tools.zip`
- [ ] `sha256sum -c` 或 Windows `Get-FileHash` 通过
- [ ] `xz -t` 通过
- [ ] manifest 的 `image.sha256` 与实际文件一致
- [ ] manifest 明确写 `test_only: true`、`verified_release: false` 和未完成项
- [ ] 下载后合并，合并文件 SHA-256 必须为 `c1c24ce986c803f30f3d9abc81049bf5d78212e0073b53e55c773f101cf8a078`
- [ ] 发布目录用版本名，不覆盖旧版本
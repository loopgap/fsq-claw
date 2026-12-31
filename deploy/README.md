# deploy —— 部署分层目录

本目录只放**板卡/机型专属**的部署资产。通用 aarch64 Linux 的部署实现留在 `scripts/deploy/`，两者不混放。

## 分层规则（判定标准只有一条）

| 判定 | 归属 | 例子 |
| --- | --- | --- |
| 对任意 aarch64 Linux 都成立 | `scripts/deploy/`（通用层） | 部署包组装、预检脚本骨架、健康探测、契约门回归 |
| 只对某块板成立 | `deploy/<board-id>/`（板卡层） | SoC/device-tree 型号、内存档位、镜像 glibc 下限、systemd 调参、板端安装布局、SSH 接线模板 |

推论（按此自查）：

- 通用脚本里**不得**出现板卡型号、板卡 IP、内存档位、单元路径等硬编码；这些只能来自板卡层的 `board.env`。
- 板卡脚本**不得复制**通用实现；它调用 `scripts/deploy/` 下的脚本，只追加本板专属判据。
- 通用层不认识"Radxa"；板卡层不认识"通用打包细节"。

## 当前板卡

| board-id | 机型 | 目录 |
| --- | --- | --- |
| `radxa-zero3w` | Radxa Zero 3W（RK3566，AArch64） | [板卡入口](radxa-zero3w/README.md)、[资料](radxa-zero3w/materials/README.md)、[运行包](radxa-zero3w/payload/README.md)、[镜像版本](radxa-zero3w/releases/README.md) |

Radxa 连接与传包遵循 [密码连接与部署规范](radxa-zero3w/SSH.md)：禁用公钥认证，不生成或安装登录密钥，保持严格主机指纹校验。外部 SSH 技能及协同代理同样遵守。

## 文件归属与版本控制

| 内容 | 归属与维护方式 |
| --- | --- |
| 板卡参数、安装/预检入口、systemd/SSH 模板 | `board.env`、板卡根脚本、`systemd/`、`ssh/`；纳入 Git，由板卡部署入口使用 |
| 镜像构建源、模板及静态 overlay | `image/`；纳入 Git，生成的 staging 留在已忽略的 `image/out/` |
| 板卡测试与接口说明 | `tests/`、`specs/`；纳入 Git，按宿主静态、FakeIo、设备实测区分验证范围 |
| 固定模型、夹具、小型离线包与预编译 boot 输入 | `assets/`、`image/offline/`、`image/overlay/boot/dtbo/`；来源与许可见各目录，身份固定于板卡根 `SHA256SUMS` |
| 大型第三方 wheel | `assets/` 中精确文件名本地保留、不入 Git；按该目录 README 获取并核对 `SHA256SUMS` |
| 版本发布事实、下载入口与恢复说明 | `releases/<version>/`；每版本独立目录，不覆盖旧版本 |
| 历史实机报告与操作记录 | 保留原文档路径，标明日期和构建身份；当前工作区状态只由[主线任务看板](../docs/specs/2026-12-04-mainline-task-board.md)维护 |
| 部署包、历史包副本、镜像、工具可执行文件及字节码 | 按现有忽略规则保留本地；不混入源码提交，不为目录整理删除历史数据 |

`materials/` 记录出处与硬件前置；机器可读参数继续以 `board.env` 为准。运行报告落到 `.sisyphus/evidence/`，过程日志与临时构建落到 `.tmp/`，不新增平行登记入口。

## 新增一块板卡（三步）

1. `mkdir deploy/<board-id>/`，复制 `deploy/radxa-zero3w/board.env` 改成新板事实（SoC、内存档位、glibc 下限、部署布局、单元名、SSH 默认）。
2. `preflight-board.sh` 沿用同一骨架：**先调** `scripts/deploy/preflight.sh`，再加本板判据，保持 `PASS/FAIL/ADV` 与退出码语义。
3. `systemd/`、`ssh/`、`README.md` 按本板填写；通用部分一行都不要复制过来。

## 与门禁的关系

在仓库根目录运行以下命令，先构建健康探针，再核对部署脚本。

```bash
cargo build --locked -p claw --bin claw
python -B scripts/quality-native-gates.py --gate deploy-script-contracts
```

入口委托给 [`xtask shell-static`](../xtask/src/shell_static.rs)。它对 `scripts/deploy/` 中登记的通用脚本和 `deploy/` 下自动发现的 `*.sh` 逐个执行 `bash -n`，跳过生成的 `payload/` 目录。ShellCheck 可用时按 `--severity=warning` 执行，缺失时记录 `SKIP`。另有健康探针和部署包布局回归。

[Deployment Script Contracts](../.github/workflows/deploy-contracts.yml) 在 Linux 上手动触发，结果独立于主线 CI。板端测试的适用范围见 [Radxa 测试说明](radxa-zero3w/tests/README.md)。

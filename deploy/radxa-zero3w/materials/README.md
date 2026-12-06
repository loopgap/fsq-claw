# Radxa Zero 3W 资料（materials）

本目录放**人读**的板卡资料：平台事实、镜像与接线要点、未核验清单、出处索引。
机器可读的部署参数**不在这里**——唯一事实源是上一级的 `board.env`。

## 纪律

- 每条事实必须带出处与日期；没有出处的写成"待实测"，不得凭印象补。
- 与代码相关的判据要指回具体文件与行号，避免二次描述漂移。
- 本目录不进产物包：产物只含 `bin/lib/config/docs`（见 `payload/`）。

## 1. 平台事实（出处：`docs/specs/2026-11-17-radxa-zero3w-microduck-preconditions.md` §2，2026-11-17 fetch）

| 项 | 事实 |
| --- | --- |
| SoC | RK3566，四核 Cortex-A55，aarch64 |
| 内存 | LPDDR4，1GB / 2GB / 4GB / 8GB 四档（出货档位影响拓扑可行性） |
| 存储 | microSD（可选板载 eMMC） |
| 无线 | Wi-Fi 6 / 蓝牙 5.4 |
| 尺寸 | 65 × 30 mm |
| 系统 | 官方 Debian/Ubuntu 镜像为 arm64 原生 Linux，含 cgroup v2 内核能力 |

## 2. 与部署直接相关的推导（不是新事实）

| 推导 | 依据 |
| --- | --- |
| 板上 glibc 必须 ≥ 2.30 | 产物交叉链接的符号上限是 GLIBC_2.30（`scripts/check-microduck-linux.sh` 的 arm64_link_provenance 断言）→ 写进 `board.env` 的 `BOARD_MIN_GLIBC` |
| 1–2 GiB 档位不宜"同机全载" | 前置文档 §3 拓扑讨论：内存决定可同时驻留的组件数；`preflight-board.sh` 用 ADV 提示而非判定 |
| 部署目录用 `/opt/fsq-claw` | 本目录 `board.env` 定义；systemd 单元与 `install-board.sh` 同源引用 |

## 3. 硬件侧未核验清单（出处：前置文档 §5，全部未实测）

| # | 项 | 未核验意味着什么 |
| --- | --- | --- |
| 1 | 舵机套件身份与标定（官方 alpha 配置为 Dynamixel，飞特/HD1910 全仓零记录） | 实机运动评估前必须登记实际舵机型号、home/rest pose 与膝符号规则 |
| 2 | 真实运动限值（`physical_motion_limits: None`，字段是 `Option<()>` 占位） | 接口限值（租约/250ms/0.25）**不是**设备安全限值；限值建模未开始 |
| 3 | 急停语义（agent 通道 stop 只清速度意图，无闩锁急停） | 不得宣称 `agent.stop` 等价物理急停；须裁决独立急停链路 |
| 4 | 设备 ACL（agent socket 0660，不识别具体客户端） | 部署前须核验 socket 访问控制与其他服务转发路径 |
| 5 | daemon 版本策略（固定 API 47 源，robotd 0.18.4） | 实机不得混跑 v60+ 未验收版本 |
| 6 | 控制环性能（45 Hz 健康门槛已备，未实测） | 实机采样属首测 |

## 4. 软件侧前置（出处：前置文档 §4.2 摘要）

- microduck `--fake` 四前置未落实前，不得在真机开 Agent 通道（`integrations/microduck/README.md` 是权威口径）。
- ARM64 完整宿主 QEMU step5 仍 BLOCKED；实机原生 Linux 是阻塞面的天然消解路径，但"替代还是并行"须新裁决。
- microduck 契约测试为 unix-only：Windows 上 0 tests 不等于通过，实机上会真正执行，应列为实机验收判据。

## 5. 出处索引

| 主题 | 位置 |
| --- | --- |
| 平台事实与拓扑候选 | `docs/specs/2026-11-17-radxa-zero3w-microduck-preconditions.md` §2–§3 |
| 软件/硬件前置清单 | 同上 §4–§5 |
| 部署链路与打包判据 | `scripts/deploy/deploy-bundle.sh` 头部注释、`docs/deploy/monitor-contract.md` |
| 构建镜像与交叉工具链 | `docker/verify.Dockerfile`、`scripts/check-microduck-linux.sh` |
| 本板部署操作顺序 | `../README.md` §3 |

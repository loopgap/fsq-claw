# 镜像修复判断（Radxa Zero 3W）

> **已被 general-r5 取代（2026-12-19）。** 当前镜像、哈希和验证结果见 [../R5-SSH-ARTIFACT.md](../R5-SSH-ARTIFACT.md)；烧录见 [../FLASHING.md](../FLASHING.md)。本文是 2026-11-23 的历史修复判断，不对应 r5 交付状态。
>
> 历史判断记录，基线日期 2026-11-23，包含后续注明日期的补充。本文不表示当前工作区的设备或镜像验收状态；最新工作区进度见[主线任务看板](../../../docs/specs/2026-12-04-mainline-task-board.md)。

- 日期：2026-11-23
- 对象：deploy/radxa-zero3w 测试镜像
- 当前已烧录基线：0a0c253c...（fsq-test-1gb-tools.img.xz）
- 摄像头候选：fsq-test-1gb-camera.img.xz，1,625,196,572 bytes，SHA256 c420ca6f...
- 结论：**先验证候选镜像，不要先为当前 agent 问题重做镜像。**

## 0. P0/P1 的性质

| 阶段 | 性质 | 解决什么 | 不解决什么 |
|---|---|---|---|
| P0 camera 候选 | **镜像交付门/硬件启用验证** | 新刷镜像首启即有 IMX219 overlay；重启后仍在；候选从 static-only 变成板上可验证 | 不修 agent、不修曝光策略、不修 413/context |
| P1 agent runtime | **功能修复** | storage 不再 8 并发即满；context 预算可解释且可进图；413 有明确处理 | 不是镜像层修复；不改相机 overlay；需修代码/配置后重打 payload/镜像 |

P0 与 P1 可以并行；不要等 P1 才验证相机，也不要用 P0 的镜像是新候选来掩盖 agent 仍未修。

## 1. 当前事实

| 项 | 状态 |
|---|---|
| 0a0c 镜像摄像头 overlay | **未内置**；当前板是手工 rsetup enable_overlays 后验证 |
| camera 候选镜像 | overlay 已静态核对；**未烧录、未启动** |
| camera 候选 manifest | camera_overlay 已写入 extlinux；candidate_validation 明确 static-only |
| 当前镜像 agent | planning 空、multimodal 413/context、8 并发 storage reservation |
| 当前镜像 robotd | --fake --no-policy；没有六个 motion policy |
| 当前镜像 NPU | 默认关闭；2026-11-24 NPU test image 已通过 driver v0.9.8、rknn_server 2.3.0、rknnlite 推理（20 次 198.62 ms）；`/dev/rknpu` 不存在但走 DRM renderD129 |
| 构建树 | candidate manifest 记录 git_dirty_entries=167，不是干净树产物 |

## 2. 哪些是镜像问题

| 项目 | 需要改镜像？ | 判断 |
|---|---|---|
| IMX219 overlay 未内置 | **是，候选已做** | 0a0c 必须手工开；camera 候选已写入 extlinux，但未启动验证 |
| 相机初始过暗 | **不一定要** | 曝光/增益是运行时 ISP 问题；手动 1500/1024/1024 可恢复，不应把固定增益烘焙进镜像 |
| agent max_tokens=512 | **不需要** | 实测无效，已恢复；这是运行时配置/预算路径问题 |
| storage reservation | **不能只靠镜像配置** | 64 条台账上限/释放逻辑在 runtime；需要先修二进制定位 leak 或容量策略 |
| multimodal 413 | **不建议只放宽 256 KiB** | 网关 body 限制是保护；优先压缩图片或单独图片入口 |
| context 2,742/3,733 | **不是镜像包大小问题** | 16k 窗口、输出/headroom/tool/media 预留；需要在 AgentConfig/预算实现修 |
| 六个 motion policy | **视目标** | 当前镜像是 --fake --no-policy；若交付要真机技能，需要另做策略包与热测试，不能只塞文件 |
| NPU/RKNN | **A 类硬件栈纳入；全速 YOLO 不默认** | 镜像已带 rknn runtime/librknnrt/rknn_server；test image 的 overlay/driver/probe、rknnlite 推理通过。但 2026-11-24 全功能并发 FAIL：803.7 MiB used / 93.1 °C / NPU 1.61 fps / camera 4.91 fps。 |

## 3. 修复顺序

### P0：先把 camera 候选变成可验证镜像

1. 校验 xz 与 SHA256；
2. 烧录 fsq-test-1gb-camera.img.xz；
3. 首启、二次启动、SSH、Wi-Fi、mDNS；
4. 检查 extlinux fdtoverlays、dtbo、imx219 2-0010、/dev/video0；
5. camera-preflight 30 帧 + 30 个 GStreamer buffer；
6. 640x480 抓图、曝光/增益检查、5 分钟相机 soak；
7. reboot 后再次检查 camera 与服务；
8. 记录通过证据，未通过则不要 promote。

注意：候选的 static-only 结论不能替代上板 PASS；当前 0a0c 手工 overlay 的 PASS 也不能转记给候选。

### P1：agent 运行时修复后再重打 payload/镜像

- 先复现 storage reservation，dump .claw-storage-ledger.json；
- 判断 64 条上限是 leak、settle 延迟还是容量设计过小；
- 修复释放/结算或调整容量策略，并加回归：N 次 health 后条目回到基线，再 8/16 并发；
- 修 context：记录 message_budget 的 max_tokens、headroom、system/tool/media 各项；确认 max_tokens 配置真的进入 AgentConfig；
- 修 body：优先缩图/压缩，不直接放宽 256 KiB；
- **只有运行时代码修好后才重打镜像**；否则只是把旧问题固化。

### P1/P2：策略包决策

- 若镜像定位是当前测试候选：保持 --fake --no-policy，明确不能声称六 policy；
- 若要交付机器人技能：加入官方六 policy，验证内存、热、50 Hz、stop/re-enable；
- 不要在没有热测试的情况下把六 policy 塞进 1 GiB 镜像。

### P2：可复现性

- 历史 0a0c candidate 来自 dirty 树 167 项；2026-12-11 当前 candidate 为 dirty 14 项（其他会话文件，未纳入本批）。
- 下一版镜像应从明确提交构建，并在 manifest 记录 clean/dirty、payload SHA、测试证据；
- 不在镜像里放临时 harness、fake provider 或测试 token 以外的秘密。

## 4. 验收门槛

| 门槛 | 要求 |
|---|---|
| 镜像静态 | xz -t、SHA、manifest、overlay 行、dtbo、unit 全通过 |
| 首启 | 首启 + 二次启动 + reboot 后服务 active |
| 相机 | /dev/video0、camera-preflight、640 抓图、5 min soak、reboot 持久 |
| 控制 | 50 Hz missed=0；六 policy 或明确 no-policy |
| agent | 至少 planning 非空、multimodal 小图可进、并发无 storage 满 |
| 资源 | 无 OOM；温度/频率有记录；10 min 压测可复现；NPU 全开时 max <= 85 °C、min available >= 250 MiB |

## 5. 现在不要做的事

- 不要因为 agent 空/413 就盲目重打镜像；
- 不要把 max_tokens=512 写进镜像配置；
- 不要把手动曝光值写死为默认；
- 不要把 static-only 候选称为板上通过；
- 不要在没有 HIL 的情况下声称真实电机/IMU/急停通过。

## 6. 下一版镜像全量归类

原则：**镜像只放“每块板都一样、首启前就必须存在、可离线复现”的东西；SSH 只放“随场景/任务/调试变化”的东西。**

### A. 必须烘焙进下一版 IMG

| 项 | 下一版镜像动作 | 验收 |
|---|---|---|
| IMX219 overlay | 在 extlinux 写入 fdtoverlays，确保 dtbo 可用；从候选直接继承或重新 provision | 首启、二次启动、reboot 后都有 imx219 /dev/video0 |
| camera 3A/ISP 服务 | 确保 rkaiq_3A、rkisp 正常启用；不写死曝光值 | camera-preflight 30 帧 + 30 buffer PASS |
| camera-preflight | 脚本、权限、依赖和路径随镜像 | 板端直接执行 PASS |
| claw / claw-gateway / robotd | 放入**修复后的** aarch64 二进制，glibc 兼容 B1 | 版本/哈希与本轮修复一致 |
| agent 稳定默认值 | 修复后的 context/max_tokens/body/storage 策略默认值 | 不再出现 2,742/3,733、413、8 并发 storage 满 |
| storage 目录/权限 | 预创建数据根、ledger 目录、正确 owner/mode；不预置运行状态 | 首启可写，ledger 可回落 |
| systemd units/profile | full profile、slice 512M（当前 test-only profile）、host/gateway/robotd 启动顺序和 restart 策略 | failed 为空；重启后仍 active |
| SSH/Wi-Fi/Avahi/hostname | 测试镜像的固定基线；测试 token/PSK 只允许隔离环境 | 首启 SSH、mDNS、Wi-Fi 可用 |
| 工具与自检 | gdb/strace/tcpdump/iperf3/sqlite3 等；preflight 脚本 | 板端可执行，无需联网安装 |
| NPU 默认 | **本批不纳入**；保持 NPU disabled、不 enable `rknpu2.service`；未来若要 NPU 再单独评审 | 当前镜像无 rknpu2 enable 链接；camera-only 基线 |
| 构建元数据 | clean commit、payload/config/manifest SHA、镜像 SHA | manifest 可追溯，不再 dirty 167 |

2026-12-12 通用能力型 profile 对 NPU 行的更新：`CAPABILITY_ENABLED=1` 时烘焙 `rk3568-npu.dtbo` + `rknpu2.service`（仍不烘焙业务 RKNN/YOLO 模型），并重开 CUPS/Samba 文件共享/fwupd-refresh（`samba-ad-dc` 明确关闭，只保留 standalone smbd/nmbd）；这只是静态候选，HIL 见 [CAPABILITY-PROFILE.md](CAPABILITY-PROFILE.md)。当前 source-fixed `general-r2`（stage `candidate-20261212-general-r2-samba-src-test`，raw `f2ca1519…`，final xz `37dcbb1f…`，1,625,129,784 B）已完成 stage/raw/final/xz 静态复核、image rootfs suite、host-only QEMU 与交叉验证 184/0/0；未烧录、未启动，HIL 未跑。

### B. 只通过 SSH/运行时部署，不烘焙

| 项 | 原因 | 放置方式 |
|---|---|---|
| 摄像头曝光/增益/分辨率/fps | 随光照和场景变化；固定值会过曝 | SSH 执行 v4l2-ctl，或测试脚本参数 |
| 六个 motion policy 文件与启用开关 | 当前镜像是 --fake --no-policy；先验证再决定是否成为产品默认 | SSH 放模型、临时改 robotd/策略；验证后再决定是否进下一版 |
| agent 会话、memory、checkpoint、ledger 运行态 | 每块板/每次测试不同；不能烘焙 | /var/lib/... 运行时生成 |
| provider URL/key/fake provider | 每环境不同，密钥不能共享 | SSH/env/本机 provider |
| 测试 harness、并发脚本、evidence | 只在测试期存在，不是产品内容 | /tmp 或测试目录，不纳入镜像 |
| 标定/校准数据、单板参数 | 单板差异 | SSH 写入数据根或部署包 |
| NPU 模型文件 | 通用 yolov8n.rknn 只用于验证，不是产品业务模型 | SSH/部署包放入数据目录，不烘焙进默认 img |

### C. 必须先修代码，再烘焙（不能只靠 SSH 配置）

| 问题 | 为什么不能只 SSH | 下一版动作 |
|---|---|---|
| storage reservation capacity full | 64 条 ledger 上限/释放逻辑在 runtime | 修代码 + 回归；再放二进制 |
| context 2,742/3,733 | 预算公式和 max_tokens 接线在 AgentConfig | 修代码 + 记录预算各项；再放默认配置 |
| 413 | gateway body policy/图片处理在代码 | 决定压缩或单独入口；再放二进制/配置 |
| planning 空 | provider→assistant 输出路径，不是镜像文件缺失 | 单独修，不与镜像混在一起 |
| camera→agent 真实链路 | 应用集成，不是 overlay | 单独实现/测试，不靠镜像 |

## 7. 一次性完善下一版 IMG 的顺序

1. **冻结范围**：只纳入 A 类；B 类继续 SSH；C 类先修代码。
2. **修 runtime**：storage、context、413、planning 分别有回归；不要用一个“大补丁”掩盖。
3. **重打 payload**：用 glibc <= 2.31 的 builder，产出 claw/claw-gateway/robotd。
4. **构建镜像**：以 camera 候选的 overlay 为基础，加入新 payload、稳定配置、systemd；
5. **静态验证**：verify.sh、xz -t、manifest、SHA、overlay/unit/权限；
6. **一次烧录**：首启 + 二次启动 + reboot；
7. **板上验收**：camera-preflight、5 min soak、50 Hz、六 policy（若纳入）、agent 小图/并发、storage 回落；
8. **通过后才 promote**；未通过只回退候选，不把失败镜像留在 final。

> 不建议为了“先看相机”把 camera-only 候选当最终版烧录；它适合做候选验证。最终版应在 P1 修完后只烧一次。

## 8. 判定口诀

- **每块板都一样 + 首启前必须有 + 离线可复现** -> IMG；
- **随场景/任务/密钥/调试变化** -> SSH；
- **改代码才能解决** -> 先修代码，再决定是否进 IMG；
- **未验证的能力** -> 不进 IMG，先 SSH 验证。

## 9. 本次没有做的事

- 没有重打最终发布 img；只生成并烧录 NPU test image 做验证（2026-12-11 晚另生成 camera-only 测试候选，未烧录）；
- 没有把六 policy、曝光值、测试 harness、通用 yolov8n.rknn 或运行态 ledger 写入默认镜像；
- 没有把 static-only candidate 称为板上通过。

## 10. NPU 历史记录（本批不纳入）

NPU 已经在 test image 上走完整条链路，不再是“只有 runtime、没有模型”的状态：

1. 修正 overlay：reg 避开 IOMMU，补 interrupt-names；driver v0.9.8 初始化成功。
2. `/dev/rknpu` 不存在不是失败：该版驱动通过 DRM renderD129 工作；debugfs version、devfreq 600 MHz 均正常。
3. rknn_server 2.3.0 active；rknnlite load/init=0。
4. 本地 yolov8n.onnx 转成 `.rknn`，板上 20 次推理 198.62 ms，输出 (1,84,8400)。
5. 300 次压力 avg 200.33 ms、max 311.13 ms、峰值 73.3 °C、MemAvailable 最低 377 MiB，无 OOM、无 NPU fault。

因此下一版把 NPU 硬件栈作为 **A 类镜像项**：overlay + rknpu2.service + 128 MiB CMA；通用 yolov8n.rknn 只是验证模型，不硬编码成业务模型。2026-12-12 的通用能力型静态候选已按此烘焙（`CAPABILITY_ENABLED=1`，见 [CAPABILITY-PROFILE.md](CAPABILITY-PROFILE.md)），但仍不包含业务 RKNN/YOLO 模型，也不代表 HIL 通过。

但 2026-11-24 的全功能并发压测 **FAIL**：5 min 峰值 803.7 MiB used / 169.9 MiB available / 93.1 °C，NPU 1.61 fps、camera 4.91 fps；3 min Microduck 7,082/7,097、15 busy、39.4 Hz。结论：**NPU 自身正确，但 1 GiB 板不能同时全速跑 camera + NPU YOLO + agent + Microduck + CPU ONNX + gateway**。因此下一版可以烘焙 NPU 驱动/服务，但必须限速或加 admission；不能默认全速视觉。

## 11. 相关文档

- ../TEST-REPORT.md
- ../tests/history/TEST-MATRIX-2026-11-23-26.md
- README.md
- ../../../.sisyphus/evidence/full-stack-20261122/TEST-REPORT.md

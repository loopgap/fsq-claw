# Radxa Zero 3W 能力覆盖与交叉验证矩阵

- 日期：2026-12-12（当前 artifact 为 source-fixed `candidate-20261212-general-r2-samba-src-test`，构建于 `9c15e118`/dirty=38；旧 `9cef2bb3`/dirty=37 artifact 已被 in-place 覆盖，仅作历史；QEMU IPv6、Samba 诊断与源修复见 §3.1；历史 22d01d5 板端 artifact HEAD 是 `34f0545`）
- 目的：把“哪些能力测过、证据在哪、哪些没测、哪些不能外推”收在一张表里，避免把历史板端结果、宿主静态结果和新镜像静态结果混写。
- 判定原则：**同一能力只有在对应证据可打开、同一构建身份可追溯时才写 PASS**；否则写 `BLOCKED`、`NOT_RUN` 或 `OUT_OF_SCOPE`。
- 本文件不是发布资格证明；完整门禁、干净树和人工审批仍未满足。

## 1. 状态口径

| 状态 | 含义 |
|---|---|
| **PASS（当前轮）** | 2026-12-11 晚本轮实际执行并通过，证据在 `round-20261211-image/`（r2 修复迭代见 `round-20261211-image-r2/`） |
| **PASS（历史板端）** | 22d01d5 板端历史上实际执行并通过，本轮未复跑；必须带日期/构建身份引用 |
| **PARTIAL（历史）** | 有通过项也有未覆盖/失败项，不能写成整体 PASS |
| **BLOCKED** | 依赖板卡、网络或物理条件，本轮无法执行；不能回填历史结果 |
| **NOT_RUN** | 没有当前证据，也没有可接受的历史证据 |
| **OUT_OF_SCOPE** | 已明确不在本批范围，不得用“未测”冒充失败或通过 |

## 2. 能力矩阵

| # | 能力 | 期望/验收口径 | 最近结果 | 证据 | 状态 |
|---:|---|---|---|---|---|
| 1 | 源码身份与部署链 | stage/final manifest 的 `git_head` 一致；与当前 `HEAD` 的漂移可见 | artifact `34f0545`；current `9cef2bb`（2026-12-12 15:46 并行会话提交 test isolation；工作树另有 deploy 改动）；artifact 两处一致；漂移不代表 artifact 链失败 | `cross-validation.md`；`cross-validation.log`；`git diff --stat 34f0545..HEAD` | **PASS（artifact 链）；WARN（当前 HEAD 漂移）** |
| 2 | payload 组装 | 17 个文件、索引 17 行、`SHA256-INDEX.txt` 可逐行校验 | 17 文件 / 20,124,404 B；索引 sha256 `e6a42cb6327068da64bbed06600f3645fd4d4ded9493a6ac06468df589281094`（2026-12-12 P0 重算）；`sha256sum -c` RC=0 | `stage-payload-atomic.log`；payload `SHA256-INDEX.txt` | **PASS（当前轮）** |
| 3 | bundle 清单 | 7 个数据文件、MANIFEST 8 行（含 `FILE-COUNT.txt`）自校验 | 7/7 文件哈希 OK；manifest 8 行 | `bundle/MANIFEST-sha256.txt`；`cross-validation.log` | **PASS（当前轮）** |
| 4 | 部署包 staging fail-closed | 故意失败时不覆盖旧 `bundle`/`board`，不遗留半成品 | 失败注入 RC=1，旧 index sha 不变，旧 payload 保留；成功跑 RC=0 | `stage-payload-atomic.log` | **PASS（当前轮）** |
| 5 | 板端原子安装 | `bin/`/`lib/` 逐文件替换、`board/` 投放、安装后重建清单 | 板端覆盖安装完成；`deploy verify` PASS；`sha256sum -c --strict` RC=0 | `board-postinstall-final.log`；`board-postinstall.log` | **PASS（历史板端，2026-12-11 16:30）** |
| 6 | 服务启动/重启 | `claw-host`、`claw-gateway`、`robotd` active，`failed` 为 0 | 三项服务 active；`systemctl --failed` 0 units | `board-postinstall-final.log`；§20.2 | **PASS（历史板端）** |
| 7 | 冷启动/重启持久性 | 清空 restart budget 后正常 cold boot；连续 reboot 许可不耗尽 | 2026-12-11 §20.2 cold boot 正常；更早的 2 次 reboot 记录存在 | §19.3、§20.2；`board-coldboot-20261211T02.log` | **PARTIAL（历史）** |
| 8 | 相机取图 | V4L2 设备存在、30 帧抓取、GStreamer 30 buffer | 30 帧、19.39 fps、`captured_bytes=363686400` | `board-camera-preflight.log`；`round.../board-camera-preflight.log` | **PASS（历史板端）** |
| 9 | 相机持续吞吐 | 5 min camera worker 无错误 | 5,810 帧、19.36 fps、`errors=[]` | `board-full-load-5min-summary.json` | **PASS（历史板端，5 min）** |
| 10 | CPU ONNX 模型 | 真实 onnxruntime 加载 pickup/pet，fixture 数值与输入/输出契约一致 | pickup held/walking fixture PASS；pet load/run PASS；YOLO 可选资源 SKIP | `board-test-onnx.log` | **PASS（历史板端，模型级）** |
| 11 | Microduck FakeIo | fake socket 契约通过 | `fake socket integration passed` | `board-test-fake-socket.log` | **PASS（历史板端）** |
| 12 | API 47 种子行为 | API 47 FakeIo seed 47/4701/4702 通过 | 3 个 seed 全部 passed | `board-test-api47.log` | **PASS（历史板端）** |
| 13 | Gateway HTTP 主链路 | `/v1/runtime`、run、ack、429/Retry-After、ack 释放槽位 | 30 次串行全部 `completed_pending_ack` 并 ack；burst 200/429/429，`Retry-After: 1`；8/8 verdict PASS | `board-matrix-30.json`；§20.4 | **PASS（历史板端）** |
| 14 | `/healthz` 与 `/v1/health` | 无 token 401；带 token 404 `not_found`；不能 200 | 两者均 noauth=401、token=404；`/v1/runtime` token=200 | `board-health-tls.log`；§20.5 | **PASS（历史板端）** |
| 15 | TLS 面 | gateway 不是 TLS 端点 | 8080 仅 HTTP；证书目录为空；TLS 探针失败 | `board-health-tls.log`；§20.6 | **PASS（历史板端，缺席判定）** |
| 16 | OTA/系统更新面 | 无运行时 OTA 通道；系统更新单元为 disabled/static | apt-daily-upgrade disabled；fwupd/packagekit static；无 OTA 工具 | `board-ota-inventory.log`；§20.7 | **PASS（历史板端，缺席判定）** |
| 17 | 非在线回滚演练 | 旧包可解、旧 `claw` 可执行、旧 `deploy verify` PASS | 旧 claw `a3bc0245…84a0`、gateway `ff2516…0f98`、robotd `d67093…0e18`；旧 verify PASS | `board-rollback-drill.log`；§20.8 | **PASS（历史板端，非在线）** |
| 18 | 健康探针（storage/WAL） | 存储台账 6 类合计、WAL 单库/合计软硬线边界 | 宿主契约 **95 通过 / 0 失败**；板端 canonical **6/7**（`log_tail` 因 audit.jsonl 缺失不可用）；矩阵 probe **2/2 PASS** | `host-health-probe-20261211b.log`；§21.4；`board-matrix-30.json` | **PARTIAL（跨层）** |
| 19 | 参数矩阵 8 项 | 8 个 verdict 全 PASS | 8/8 PASS（含 `probe_storage_ledger`、`probe_wal_db_sizes`） | `board-matrix-30.json`；§20.4 | **PASS（历史板端）** |
| 20 | 5 min 全负载 | 8 worker 全部 exit 0；资源/事件可解释 | 316.63 s；8/8 exit 0；camera 5,810；ONNX 4×65,341–66,800 loops；gateway 38,721 全 200；microduck 14,999/14,997/2 busy；峰值 489.2 MiB / 85.6°C / load 10.06 | `board-full-load-5min-summary.json`；`board-full-load-5min-samples.csv` | **PASS（历史板端，2026-12-11 早）** |
| 21 | 本轮 5 min 健康压测 | 新一次 5 min health-only 可产出 summary | SSH `Connection reset`；随后 ping/22 超时；无 summary/samples | `board-full-load-attempt.log`；`board-reachability-final.txt`；`board-probe-final.ndjson`；§21.5 | **BLOCKED** |
| 22 | 网络配置渲染 | 1 profile、SSID/priority/retries/auto；特殊 SSID；重复 SSID 拒绝 | 7/7 unittest PASS；network contract PASS | `host-network-render.log`；`host-network-contract.log` | **PASS（当前轮，宿主静态）** |
| 23 | Avahi/SSH DNS-SD | `.local` 解析、SSH DNS-SD 广播 | 历史板端 `fsq-test.local` 解析、`_ssh._tcp` 记录存在 | `board-real-network.log` | **PASS（历史板端）** |
| 24 | 镜像 staging/apply | overlay、hostname、权限、camera overlay、NPU disabled | `verify.sh: static checks passed`；apply RC=0；config 0640 root:claw | `image-verify.log`；`image-apply-camera.log`；`image-apply-race.log` | **PASS（当前轮）** |
| 25 | 镜像内清单固化 | 应用后 `FILE-COUNT=29`、MANIFEST 30 行、逐行校验 | 29/30；`claw deploy verify` PASS；`PYCACHE=0` | `image-static-verify.log` | **PASS（当前轮）** |
| 26 | 镜像压缩/打包 | xz 完整、大小/哈希可复核 | r2：1,624,217,196 B；sha256 `12056445…1f205`；`xz -t` PASS；`.sha256` 与实测一致；旧 20261211 候选 1,624,223,324 B 保留历史 | `round-20261211-image-r2/`；r2 manifest；`xz -t` 输出 | **PASS（r2）** |
| 27 | 新镜像首启/二次启动 | 新 `.img.xz` 烧录后能启动并保持配置 | 未烧录、未启动 | 无 | **NOT_RUN** |
| 28 | NPU/YOLO | 本批明确不启用 | `NPU_ENABLED=0`；无 `rknpu2.service`；dtbo disabled | `image-static-verify.log`；§21.3 | **OUT_OF_SCOPE** |
| 29 | 真实电机/HIL/急停 | 真实物理链路 | 未做 | 无 | **OUT_OF_SCOPE（本批未纳入）** |
| 30 | 真实 LLM provider | 真实公网 provider 调用 | 历史为 placeholder/未验证；本批不纳入 | §17.2 U12；§21.1 | **OUT_OF_SCOPE（本批未纳入）** |
| 31 | 8/24 h soak | 长稳 | 本批只允许短时 bounded soak | 无 | **OUT_OF_SCOPE（本批未纳入）** |
| 32 | GUI/TUI 板端 E2E | 板端 GUI/TUI | 未验证 | §17.1 | **NOT_RUN** |
| 33 | Gateway HTTP 宿主 qemu | 同一 gateway 二进制在 qemu 下的 auth/路由行为 | `/healthz` 与 `/v1/health` 无 token 401、带 token 404；`/` 同样；`/v1/runtime` 无 token 401、无宿主 502；TLS 000 | `host-gateway-http.log` | **PASS（当前轮，宿主 qemu）** |
| 34 | CLI 帮助/版本面 | 14 个 `claw` 子命令 help + version，gateway/robotd help | 全部 RC=0 | `host-cli-smoke-20261211.log` | **PASS（当前轮，CLI 面）** |
| 35 | Microduck 宿主 qemu | robotd `--fake --no-policy` 的 FakeIo/API 47 契约 | fake socket integration passed；API 47 三个 seed passed | `host-fake-socket.log`；`host-api47.log` | **PASS（当前轮，宿主 qemu）** |
| 36 | CPU ONNX 宿主尝试 | WSL onnxruntime 可运行同一模型 | `ModuleNotFoundError: onnxruntime`；无模型级结果 | `host-onnx-smoke.log` | **BLOCKED（宿主缺依赖）** |
| 37 | Gateway → live claw E2E（宿主 qemu） | 启动真实 `claw serve` + gateway，经 HTTP 读 runtime | `/v1/runtime` 无 token 401、错 token 401、正确 token **200**；`/healthz`、`/v1/health`、`/health` 带 token 404；socket/gateway ready | `host-claw-gateway-e2e.log` | **PASS（当前轮，宿主 qemu 全链路）** |
| 38 | 新镜像静态安全面 | 镜像内 OTA/TLS/单元/camera overlay 的静态事实 | `FILE_COUNT=29`；`rauc/swupdate/ostree/rpm-ostree/mender` 均 absent；`fwupd` 存在但无设备；`/etc/fsq-claw` 无 `*.pem/*.crt/*.key`；claw-host/gateway/robotd 均 enabled；`memory/logs/tmp` 目录由 `StateDirectory` 预建但为空；`restart-budget.json` 未生成（首启创建；宿主模拟已验证）；`30-boot-permit.conf` 指向 `/var/lib/claw-agent/memory`；camera overlay 1 处；baked `test_fake_socket.py`/`test_api47_seeded.py`/`test_onnx_models.py` 哈希与仓库一致 | `image-static-security-surface.log` | **PASS（当前轮，静态）** |
| 39 | 首次启动数据布局（宿主 qemu 模拟） | 无预置 data root/restart record 时，`claw serve` 以相对 `memory` 建布局并服务 gateway | socket ready；`memory`/`control`/`restart-budget.json` 均由首次启动创建；`/v1/runtime` 无 token 401、正确 token **200** | `host-claw-freshstart-e2e.log` | **PASS（当前轮，宿主 qemu）** |
| 40 | 重启许可 fail-closed（宿主 qemu 模拟镜像布局） | 首次登记、permit 后第二启、无 permit 第三启必须被拒绝 | first alive + record；permit RC=0（`last_15_minutes=1`、`permit_pending=true`）；second alive；third alive=no 且报 `restart permit has not been granted`；final `permit_pending=false` | `host-restart-simulation.log` | **PASS（当前轮，宿主 qemu）** |
| 41 | 镜像安全校验器 fail-closed（宿主） | 故意传入错误期望值时，verifier 必须失败而不是固定 PASS | `EXPECTED_FILE_COUNT=28` → RC=1、`VERIFY_SECURITY_FAIL`；正确值 29 → `VERIFY_SECURITY_PASS`、RC=0 | `image-static-security-negative.log` | **PASS（当前轮，宿主）** |
| 42 | 镜像 rootfs 内测试（chroot + qemu-aarch64 user） | 只读挂载 p3，用镜像自带二进制/脚本跑 manifest、deploy verify、CLI、ONNX、FakeIo、API47、dependency preflight、gateway E2E、health 与 fsck | manifest 29/29；deploy verify PASS，负测 RC=1；CLI help 12/12；ONNX/FakeIo/API47 RC=0；dependency preflight PASS；gateway `/v1/runtime` 无/错 token 401、正确 token 200，`/healthz`/`/v1/health` 带 token 404；health 的 binary/gateway/agent/disk 4 点 PASS（storage/WAL/audit 空属首启未产生数据）；config 从 XDG 路径真实加载（`CONFIG_BAKED=yes`/`CONFIG_IMAGE_LOADED=yes`/`CONFIG_LOADED=yes`）；restart-permit 首启前 RC=1；静态启动链 `BOOT_STATIC_RC=0`；e2fsck 干净；camera baked 修复脚本在无 USB 总线 chroot 为 RC=2 `NO_CAMERA` | `round-20261211-image-r2/image-rootfs/` | **PASS（当前轮）** |
| 43 | 镜像 config/camera 修复固化 | 模板补全必填字段、XDG 路径、camera 脚本、manifest 同步 | `CONFIG_BAKED=yes`/`CONFIG_IMAGE_LOADED=yes`/`CAMERA_IMAGE_RC=2`；E2E/health 在 config 加载下 PASS；verify-security PASS | `round-20261211-image-r2/image-rootfs/`；`image-security/verify.log`；`TEST-REPORT.md §21.11` | **PASS（当前轮）** |

| 44 | 板端 live 部署/health/gateway（22d01d5） | 板端 `/opt` 部署、health 7 点、gateway 鉴权与路由 | `claw deploy verify` PASS（30 文件/MANIFEST 31 行）；health **7/7 PASS**（数据根 `/var/lib/claw-agent-v5/runtime`）；`/v1/runtime` 正确 token 200、无/坏 token 401；`/healthz`、`/v1/health`、`/health` 带 token 404；服务均 enabled | `round-20261211-image-r2/board-r2-suite.log`、`board-r2-health.log`、`board-r2-http.log` | **PASS（当前轮）** |
| 45 | 板端 30 次串行 ACK + burst 参数矩阵 | 30 次串行 health 完成并 ACK，burst 准入与 Retry-After | 30/30 `completed_pending_ack` + ACK 200；burst 3 → 1×200 + 2×429 且 `Retry-After`；ack 后立即 200；8/8 verdicts PASS | `round-20261211-image-r2/board-param-matrix-30.json`、`.log` | **PASS（当前轮）** |
| 46 | 板端相机/网络实机 | r2 修复版 camera-preflight、真实 wlan0/avahi/ssh | 相机 30 帧/19.39 fps/425,088,000 B/`CAMERA_PREFLIGHT_PASS`；网络 `RESULT=PASS`（wlan0 192.168.137.181、Avahi、SSH DNS-SD） | `board-r2-camera.log`、`board-r2-network.log` | **PASS（当前轮）** |
| 47 | 板端 TLS/OTA 静态面 | 在线 systemd、监听端口、证书/OTA 单元 | 仅 8080 监听、无 gateway TLS；无 rauc/swupdate/ostree/mender；`fwupd` static/inactive；证书非 gateway TLS | `board-r2-tls.log` | **PASS（当前轮，静态）** |
| 48 | 非 live 回滚恢复 | 备份 tarball 解到 `/tmp` 后校验/运行 | 30 文件恢复、MANIFEST RC=0、`claw deploy verify` PASS；未改动在线 `/opt` 与 systemd | `board-r2-rollback-verify.log` | **PASS（当前轮，非 live）** |
| 49 | 板端 5 分钟混合负载（无 NPU/电机） | 相机 + 4×ONNX + 8 路 gateway + agent 突发；负载后 health | 315.13 s；相机 5,809 帧/19.36 fps；4×ONNX 69,918–73,695 loops/0 错误；gateway 41,132 请求/0 错误；agent 5 轮 3×429+1×200 均 `completed_pending_ack`；峰值 used 483.9 MiB/min avail 489.8 MiB/85°C/load 9.63；负载后 health 7/7 | `round-20261211-image-r2/board-full-load-5min/summary.json`、`board-full-load-5min.log`、`board-r2-health-postload.log` | **PASS（当前轮）** |
| 50 | 板端 4 路并发 agent 准入 | 4 路并发提交 `microduck health` + ack | 3×429 `busy`、1×200；200 run `completed_pending_ack`、ACK 200，符合 `max_concurrent_runs=1` | `board-agent-probe.json` | **PASS（当前轮）** |
| 51 | 直接 SSH 复跑验收面 | 新开 SSH 会话重跑 deploy/manifest/health/HTTP/TLS/相机/网络/5 次矩阵/4 路准入 | deploy verify PASS、health 7/7、HTTP 401/200/404、camera PASS、network PASS、matrix 5/5+burst、agent 1×200+3×429 | `round-20261211-image-r2/board-direct-ssh.log`、`board-direct-matrix-5.json`、`board-direct-agent-probe.json` | **PASS（当前轮）** |
| 52 | 直接 SSH 60 s 混合负载 | 相机 + 4×ONNX + 8 gateway + agent（无 NPU/电机） | 66.27 s；所有 worker exit 0；1,157 帧/19.27 fps；4×ONNX 20,179–20,694 loops/0 错误；gateway 11,409/0；峰值 462.9 MiB/510.7 MiB/83.9°C/load 6.76 | `board-direct-full-load-60s/`、`board-direct-full-load-60s.log` | **PASS（当前轮）** |
| 53 | 隔离实例 crash/restart | 独立 data root/socket，提交→完成→ACK→kill -9→restart permit→重启→health | `ISO_RUNTIME_PASS`；SOCKET/GATEWAY ready、START 200、completed_pending_ack、ACK 200、RESTART_PERMIT_RC=0、HEALTH2_RC=0 | `board-iso-runtime-test.log` | **PASS（当前轮，隔离实例）** |
| 54 | 安装/回滚失败注入 | 损坏/缺文件 bundle fail-closed + 安装根不变 | `ISOLATED_INSTALL_PASS`；正测 APPLY/VERIFY/MANIFEST=0；CORRUPT/MISSING RC=1 且 fail-closed=1；ROLLBACK_UNCHANGED=1 | `board-isolated-install.log` | **PASS（当前轮，隔离根）** |
| 55 | 存储损坏自动恢复 | 主库破坏、保留 paired backup/WAL 后提交 run | 启动日志 paired startup backup；runtime 200；START 200；completed_pending_ack；RESTORED=1 | `board-corrupt-db-run.log` | **PASS（当前轮，隔离实例）** |
| 56 | 存储损坏无 backup/WAL | 运行时暴露 storage_recovery 与 health 的关系 | `/v1/runtime` 200 body mode=storage_recovery、reconciliation_required=true、startup_error=paired recovery failed；旧 health 7/7 RC=0（历史盲区）；新增 runtime_recovery 同形 fake 判 threshold RC=1，live 8/8 PASS | `board-corrupt-db-run-nobackup.log`、`board-runtime-recovery.log`、`board-health-8probe.log` | **PASS（当前轮修复；实际损坏库未用新探针复跑）** |
| 57 | 审计日志不可写 | logs 目录只读时 host 初始化必须 fail-closed | 无 socket；stderr audit logger initialization failed Permission denied；SOCKET_READY=0 | `board-audit-readonly.log` | **PASS（当前轮，隔离实例）** |
| 58 | HTTP API 合法/否定路径矩阵 | 隔离 gateway 的 auth/routing/start/replay/ack/SSE/413/429/preview | `HTTP_MATRIX_PASS`；401/403/404/400/502/200/429/409/502/413 均按预期；idempotency_conflict 在 diagnostic profile SKIP | `board-http-matrix.log` | **PASS（当前轮，隔离实例；1 SKIP）** |
| 59 | SSH/热点掉线恢复 | 主机热点客户端丢失后不重启板子的恢复 | 11004 事件；ping/SSH 超时；热点 Stop/Start 后 ping 3/3、SSH_OK、uptime=9:13、服务 active；脚本 no-op exit 0 | `board-hotspot-recovery.log` | **PASS（当前轮，主机侧恢复）** |

| 60 | 磁盘满启动 | tmpfs 8 MiB 填满后启动 host（stderr 输出到满盘外） | `SOCKET_READY=0`、`SERVE_RC=1`、`OUTSIDE_LOG_SIZE=251`；stderr `No space left on device`；满盘内 `serve.log` 0 字节为 ENOSPC 重定向预期 | `board-diskfull.log` | **PASS（fail-closed，显式诊断）** |

状态计数（60 项）：**当前轮 PASS 35**、**历史板端 PASS 15**、**PARTIAL 2**、**BLOCKED 2**、**NOT_RUN 2**、**OUT_OF_SCOPE 4**。

## 3. 交叉验证结果

2026-12-11 晚运行 `deploy/radxa-zero3w/tests/cross_validate.py`，结果是 **183 PASS / 0 FAIL / 1 WARN**。它验证的是“同一构建身份”的链，不是新的板端行为：

| 链 | 校验 | 结果 |
|---|---|---|
| 源码 → stage | stage/final manifest `git_head` 均为 `34f0545d1f74f66d10ae14e7b7eb17bd70fede63`；artifact 一致 | PASS |
| artifact → current HEAD | current HEAD `9cef2bb`；并行会话推进，工作树另有 deploy 改动；不是 artifact 链失败 | **WARN（不是 FAIL）** |
| payload → stage | stage `payload_manifest_sha256` == `payload/bundle/MANIFEST-sha256.txt` 的 sha256 `422bac23…e4e148` | PASS |
| payload → payload | `SHA256-INDEX.txt` 17 行逐行校验；bundle 7 数据文件/8 行 | PASS |
| payload → stage overlay | 7 个 bundle 文件与 8 个 board 文件逐文件哈希一致 | PASS |
| stage → image | 应用镜像静态日志 `file_count=29`、`manifest_lines=30` | PASS |
| image rootfs → evidence | p3 只读 chroot：manifest 29/29、deploy verify 正/负、CLI、ONNX/FakeIo/API47、preflight、gateway E2E、health 必需点、fsck | PASS |
| image → pack | final xz 大小 1,624,217,196 B、sha256 `1205644517430926cf311ecaf0f03ccc21c60d3f6c8b47f94c50b197add1f205` 与 r2 manifest 一致 | PASS |
| pack → 文档 | README / TEST-REPORT / FLASHING 均引用同一 xz 大小与 sha256 | PASS |
| 板端 JSON → 文档 | 316.63 s、5,810、38,721、14,999/14,997、489.2/484.5 MiB、85.6°C、30/30、200/429/429 均在报告中 | PASS |
| 板端 / 宿主 HTTP 交叉 | board `board-health-tls.log` 与 host `host-gateway-http.log` 的 `/healthz`、`/v1/health` 401/404 一致；两端 TLS 均不可用 | PASS |
| 宿主 gateway → live claw | `host-claw-gateway-e2e.log`：socket/gateway ready；`/v1/runtime` 401/401/200；health 端点 404 | PASS |
| 新镜像静态安全面 | `image-static-security-surface.log`：29 文件、无 TLS 证书、无 OTA 框架、服务 enabled、camera overlay 存在 | PASS |
| 首次启动布局 | `host-claw-freshstart-e2e.log`：memory/control/restart record 由首次启动创建，runtime 200 | PASS |
| 重启许可 | `host-restart-simulation.log`：首启登记、permit 后二启、无 permit 三启 fail-closed | PASS |
| 安全校验器负测 | `image-static-security-negative.log`：错误期望值 RC=1、`VERIFY_SECURITY_FAIL` | PASS |
| 宿主全量批次 | `host-comprehensive-20261211.log`：syntax OK、Py compile OK、network 7/7、deploy-bundle 6/6、health 95/0、image verify PASS、cross 183/0/1 WARN | PASS |

### 3.1 2026-12-12 通用能力型镜像静态候选（不改变上表计数）

本行是**新增静态候选**，不是对第 28 行历史结论的改写：

| 项 | 验证面 | 结果 | 证据 |
|---|---|---|---|
| 通用 capability image 静态 | `CAPABILITY_ENABLED=1` stage + raw；NPU overlay/service、音频 user wants、CUPS/Samba/fwupd 服务 wants、camera overlay、无 display-manager | `VERIFY_SECURITY_PASS`：`FILE_COUNT 29`、`CAMERA_OVERLAY 1`、`NPU_OVERLAY 1`、`NPU_RKNPU2_SERVICE enabled`、`AUDIO_USER_* enabled`、`SERVICE_CUPS_* enabled`、`SERVICE_SMBD_SERVICE enabled`、`SERVICE_NMBD_SERVICE enabled`、`SERVICE_FWUPD_REFRESH_TIMER enabled`、`SERVICE_SAMBA_AD_DC absent`、`DNSMASQ_WANTS absent`、`UPOWER_WANTS absent`、`DEFAULT_TARGET /lib/systemd/system/multi-user.target`、`DISPLAY_MANAGER absent`、`DATA_ROOT_LAYOUT 0`、`SAMBA_ACTIVATION_SMBD_SERVICE=dropin`、`SAMBA_ACTIVATION_NMBD_SERVICE=dropin`；raw 8,074,662,912 B，sha256 `f2ca151917a6bf14e539be0c46f565fcf5dc095b79c054d481cd1d68c7b0a989`；final xz 1,625,129,784 B，sha256 `37dcbb1f83656033a698322090553058c9bf39536302727c2eb45684b9fbeb4c`，xz -t PASS；`IMAGE_ROOTFS_RUN_ALL_PASS` | `round-20261212-general-r2/samba-fixed-artifact/` 的 verify-security/image-rootfs/cross-validation/final-check-image，`final-general-r2-fixed.manifest.json` |

| QEMU 全系统 rootfs 启动（host-only，test-only kernel） | vendor kernel 缺 `CONFIG_VIRTIO_MMIO/BLK/PCI`/`SERIAL_AMBA_PL011`/`NET_9P`，不能直接启动；独立 mainline 6.1.84 测试内核（`CONFIG_IPV6=y`）+ qcow2 overlay 启动 fixed general-r2 raw | `BOOT_MARKER=1`/`PANIC_MARKER=0`（serial `ttyAMA0` login；userspace 1min 36.112s）；PCI/9P smoke 历史证据仍为 `QEMU_PCI_BLK_PASS`/`QEMU_9P_MOUNT_PASS`/`QEMU_9P_FILE_PASS`；fixed raw 的 QEMU Samba state probe 为 `Type=simple`/`ActiveState=active`（nmbd/smbd） | `round-20261212-general-r2/samba-fixed-artifact/qemu-fullboot-*`、`qemu-samba-state-serial.log`、`cross-validation-general-r2-fixed.md`（184/0/0） | **PASS（host QEMU，非板端/非厂商内核）；Samba systemd 激活已由 state probe 证明，不等于板端共享/HIL** |

| QEMU guest 运行时套件（`init=/bin/sh` + 9P，host-only） | 真实 rootfs 下 manifest/deploy/CLI/config/camera/unit/runtime/HTTP/health/first-boot；service-user uid/gid probe；手工 service smoke | `QEMU_GUEST_SUITE_PASS`、`GUEST_SUITE_RC=0`：manifest/deploy/CLI 12/12/config/camera RC=2/unit 静态/robotd+claw socket/gateway `HTTP_NOAUTH=401`+`HTTP_AUTH=200`+`HEALTHZ=404`；`HEALTH_RC=2 HEALTH_PASS=5`（ledger/WAL/audit 首启 unavailable）；`FIRSTBOOT_PERMIT_RC=1`；`CLAW_USER_SOCKET=1`；`testparm` RC=0、`smbd` 445、`nmbd` UDP 137/138、`cupsd`、`sshd` 22；`smbclient` 镜像内缺失 | `round-20261212-general-r2/qemu-guest/`、`qemu-guest-ipv6/`（8 个）、`qemu-simulation-summary.md` | **PASS（host QEMU guest，非板端/HIL）** |

**边界**：这一项只证明镜像静态内容；内核启动、NPU probe/推理、PipeWire 启动与音频输出、CUPS/Samba/fwupd 板端运行时、相机/Wi-Fi/BT 实机回归均未执行，仍为 HIL NOT_RUN。QEMU 行为只证明 test-only kernel + 真实 rootfs 的 host 启动；fixed artifact 的 QEMU Samba state probe 证明 nmbd/smbd 的 systemd `Type=simple` 激活，但不等于板端共享/HIL。旧 `qemu-fullboot-samba-runtime/` 只是复制 raw 上的手工 drop-in 诊断，保留为历史；当前交付镜像已包含 drop-in。第 28 行历史 OUT_OF_SCOPE 保持原样，避免把静态候选冒充为已完成板端能力。2026-12-13 另在旧板 22d01d5 上原地安装 fixed stage `.deb` 并重启：Samba/CUPS/NPU 服务、camera、health 8/8 已做部分 HIL（`board-fixed-install-20261213/`），但这不是 fresh fixed-image first boot，完整 HIL 仍 NOT_RUN。2026-12-13 的 `board-service-probes-20261213/` 又在同一旧板上做了可逆服务补测：Samba 认证账户 + `[homes] read only=no` 后 Windows 写/读 PASS（两次重启后仍 PASS）；音频用 persistent profile + 用户服务使 HDMI sink 在第二次重启后出现，但真实可听播放未验证；BT 解除 `bt_default` soft-block 并重建 `rsetup-hciattach@ttyS1` 后 hci0 `UP RUNNING`（AIC8820，7C:E7:12:05:F7:85），`bluetoothctl scan on` 发现设备，pairing/连接未测。以上均为旧镜像 in-place 板端补测，不是 fixed artifact 首启，也不改变完整 HIL NOT_RUN 的边界。

**计数差异说明**：payload bundle 是 7/8（只含 bundle）；staging overlay 是 31 个文件（29 个数据文件 + 2 个清单），但 overlay 里仍是 bundle 的 7/8 清单；真正应用镜像后 `provision_image.py` 才刷新为 **29/30**；板端安装后因既有 `tests/__pycache__` 得到 **30/31**。三者不是同一层，不能互相替代。

## 4. 未完成项与下一步

1. 板卡恢复后必须补跑：§21.5 的 5 min health-only、30 次 ACK、参数矩阵、`/healthz` + `/v1/health`、TLS/OTA/回滚的当前轮复跑。
2. 新镜像 `fsq-test-1gb-camera-20261211.img.xz` 需要独立 SD 卡烧录，做首启、二次启动、reboot、服务 active、camera preflight；未完成前第 27 行保持 `NOT_RUN`。
3. 历史板端结果只能引用，不能因为本轮校验了 JSON/文档一致就改写成“本轮 PASS”。
4. NPU/YOLO 业务运行、真实 HIL、真实 LLM、8/24 h 仍按既有边界排除；2026-12-12 能力型镜像只在静态层烘焙 NPU 硬件栈（§3.1），不等于 NPU 推理或全并发能力已验收。
5. 宿主健康探针必须带 qemu 包装（`CLAW_PROBE_BIN`/`CLAW_BIN`）；缺包装时出现的 70/25 是环境失败，不是契约回归，已不作为结论引用。

## 5. 相关入口

- 测试报告：[../TEST-REPORT.md](../TEST-REPORT.md) §19–§21
- 资产清单：[ASSET-INDEX.md](ASSET-INDEX.md)
- 测试入口：[README.md](README.md)
- 镜像说明：[../image/README.md](../image/README.md)
- 交叉验证脚本：[cross_validate.py](cross_validate.py)
- 交叉验证输出：[../../../.sisyphus/evidence/deploy-22d01d5-20261211/round-20261211-image/cross-validation.md](../../../.sisyphus/evidence/deploy-22d01d5-20261211/round-20261211-image/cross-validation.md)

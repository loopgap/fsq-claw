# Microduck robotd Agent socket 实验补丁

这个补丁针对官方 Microduck commit `d13be2c1a2f4b1e0b0e499b08b92f870518b1384`。它处于开发验证阶段，只允许 `robotd --fake --agent-socket ...`；代码拒绝在真实机器人或 MuJoCo 模式打开 Agent socket。该限制不能替代设备鉴权、独立急停或真实设备验证。

依赖的预计支持范围与推荐版本见[开发工具链](../../docs/DEV.md#开发工具链)。本补丁继续固定上游提交、原锁文件与部署 SDK；主机 Rust stable 的升级不替换 Linux 私有 Rust 1.99.1 sysroot，也不代表较新 SDK 或上游版本已兼容。独立部署合同 CI 保留其 Rust 1.99.1 / Python 3.15.2 pin。

将 `robotd-agent.patch` 应用于该版本的干净源码副本，在 Linux 上使用原始 `Cargo.lock` 构建。测试必须使用 `--fake`：

```sh
git apply --check /path/to/robotd-agent.patch
git apply /path/to/robotd-agent.patch
cargo test --locked -p robotd --bin robotd agent::tests
cargo build --locked -p robotd
python3 /path/to/integrations/microduck/tests/test_fake_socket.py /path/to/target/debug/robotd
python3 /path/to/integrations/microduck/tests/test_api47_seeded.py /path/to/target/debug/robotd
```

联调脚本自行启动 `robotd --fake --no-policy`，在临时目录创建两个 Unix socket 并在结束时关闭进程；不要向脚本传入其他程序。

固定种子测试使用 `47`、`4701`、`4702`，每次启动两个隔离实例并交错两个 Agent 连接，检查无效序号、截止时间、租约、会话、观测、速度、损坏帧及人工接管；同时核对旧租约失效、各实例的 applied 与原请求匹配，以及一个实例被人工接管时另一个实例仍可控制。上游 API 47 将 `robot.move` 定义为带 `vx`、`vy`、`vyaw` 的通知，`robot.stop` 返回 `accepted`，`robot.health` 返回 `healthy`；测试使用这些实际接口。Agent 方法是本补丁新增接口，并非官方 API。

`--socket` 是已有人工控制接口；手柄、App 和有访问原 socket 权限的其他客户端同属一个受信来源集合，代码不识别具体客户端。人工动作的请求与通知会请求撤销 Agent 租约并锁定 Agent 控制。原 socket 的 `robot.stop` 保留 `accepted` 响应，表示停止意图已登记；使用独立人工连接可避免它排在同一连接较慢的请求之后。交接未完成时，`agent.release_manual` 和新租约请求返回 busy 或 control unavailable；解除人工锁定会清零速度，不会授予新租约。其他带 id 的人工请求在锁忙或交接未完成时返回 busy，表示该动作未被接受，但可能已请求人工接管。人工速度通知只保留最新值及原接收时间；上游其他通知仍使用各自原有的槽、位集和队列。原 socket 的访问控制和其他服务转发路径必须在部署前核验；两个 socket 本身不提供身份认证。Agent socket 沿用上游 `0660`，仅供受控测试环境。

Agent socket 是每行一个 JSON-RPC 2.0 对象；请求 id 为非负整数，响应原样返回 id，帧上限 65536 字节。每个客户端必须在同一连接内使用：

- `agent.observe`：返回 `session`、`observation`、`captured_ms` 和官方 `robot.state` 帧；`captured_ms` 是传感器读取时的 Linux 单调时钟毫秒，读取失败、超时或过期时返回错误。每个连接保留自己的最新观测，其他连接的读取不会使其失效。FakeIo 的数据只是假体数据。
- `agent.acquire`：返回 `session`、`lease` 和 `expires_ms`；只有一个连接可持有租约。手动锁定时拒绝。
- `agent.move`：发送 `action_id`、`session`、`lease`、`sequence`、`deadline_ms`、`observation`、`vx`、`vy`、`vyaw`。序号严格递增，接收前检查会话、租约、截止时间和观测；控制周期写入前再次检查。初版测试使用租约 1000 ms、观测与截止时间最多 250 ms、各速度分量绝对值不大于 0.25，这些不是设备安全限值。
- `agent.stop`：发送 `action_id`、`session`、`lease`、`sequence`、`deadline_ms`，清零速度并撤销租约。断线也撤销。结果的 `accepted: true` 只说明请求被接收并写入意图，不证明控制周期完成、物理静止或紧急停止。其他动作返回 unavailable；不能自动重放。
- `agent.applied`：只读返回 `{"applied": null}` 或最近一条成功写入 FakeIo 的控制周期记录，包含 `session`、`lease`、`action_id`、`sequence`、`observation` 和单调时钟 `applied_ms`。调用方须与原请求逐项匹配；记录可能被后续动作覆盖。成功写入可能是安全门控后的保持姿态，不能证明速度指令生效或动作完成；停止没有此记录。
- `agent.control`：不等待动作锁，返回 `session`、`pending`、`in_flight`、`manual`。`pending` 表示人工交接仍在等待旧周期结束；`in_flight` 表示受仲裁保护的 `safety.apply` 尚未返回，并不涵盖周期内其他 I/O。只有 `pending: false` 且 `manual: true` 表示人工交接已完成。查询可使用独立 Agent 连接；其他 Agent 方法在仲裁锁忙时返回 `busy`。

写入领取与人工停止通过同一个原子状态确定先后。已经领取的 FakeIo 写入可以在停止被接受后完成并保留原动作的 `Applied`；交接完成后不会再提交旧周期。若同步 I/O 挂起，`pending` 会保持为真，不能承诺交接延迟、物理静止或停止距离。原有平滑和控制器历史保持上游语义。该补丁需独立审查、控制环性能评估、设备 ACL 验证和匹配设备、固件及校准的 HIL 才可考虑移除 `--fake` 限制。

## 构建研究档

在统一验证镜像内从仓库根运行。默认的 `linux-embedded` 宿主用于通用无界面服务，传入设备 socket 时会拒绝启动。查询 Microduck 健康状态时用 `--microduck` 选择 `microduck` feature。省略目标会依次构建 x86_64 和 AArch64。下例在 x86_64 上联调。为 ARM64 构建时，将 `target` 改为 `aarch64-unknown-linux-gnu`，选用同一目标的 [robotd 构建](#固定来源的离线发布构建)，在架构匹配的 Linux 环境运行联调。

```sh
export MICRODUCK_BUILD_DIR=/repo/.tmp/microduck-linux-build
export CARGO_TARGET_DIR=/target
target=x86_64-unknown-linux-gnu
build="/path/to/robotd-build/$target"
sh scripts/check-microduck-linux.sh --microduck "$target"
package="$MICRODUCK_BUILD_DIR/microduck/$target"
python3 -B tools/embodied/smoke_gateway.py "$package/bin/claw" \
  "$package/bin/claw-gateway" "$build/robotd"
```

测试会启动独立的 FakeIo 进程，检查健康与强制不健康两种结果、事件流、确认和回放。宿主、Gateway 和随包采样器默认使用 `embedded-release`（体积优化）。性能对照用 `sh scripts/check-microduck-linux.sh --microduck --profile release "$target"`，再将 `package` 指向下表中的包目录。两种 Cargo profile 共用编译缓存和构建锁。依赖树与加载报告保存在各包的上一级目录，文件名含目标架构。

| 目录相对 `$MICRODUCK_BUILD_DIR` | `embedded-release` | `release` |
|---|---|---|
| 通用 `linux-embedded` | `$target/` | `release/$target/` |
| 研究 `microduck` | `microduck/$target/` | `microduck/release/$target/` |

脚本对所有 AArch64 宿主执行 8 MiB 上限，CI 对 `linux-embedded` 的 AArch64 宿主另有 [7 MiB 上限](../../docs/QUALITY_GATES.md#binary-size-budgets)。运行时保留 `bin/` 与 `lib/claw/` 的相对位置。研究档另带独立采样器 `$package/bin/microduck_observe`。板端 `deploy-bundle` 只收录宿主、Gateway 与显式提供的 `robotd`，采样器需单独取出，保存到实验目录。

在干净且构建前后 HEAD 一致的 Git 检出中，脚本通过检查后写入 `$package/artifact-manifest.json`。清单记录宿主、随包文件、Cargo.lock、配置模板和相邻检查报告的 SHA-256，研究档另记适配器源码树。构建需同时取得编译缓存和输出目录的独占锁，随后使待构建目标的旧清单失效。源码有改动或无法核对版本时仅生成开发包。

登记使用这个宿主的实验时，将 `--build "$package/artifact-manifest.json" --artifact "$package/bin/claw"` 传给 [trials.py record](../../tools/embodied/README.md#登记核对和对比实验)。单独采样时登记实际使用的 robotd。在 [Radxa Zero 3W](../../deploy/radxa-zero3w/README.md) 上另行核对部署配置和设备校准。模板摘要仅标识源码中的示例配置。

## 原生与受管执行对照

在 Linux 仓库根目录使用[固定来源构建](#固定来源的离线发布构建)的 `robotd`。下面的 Rust 测试会自行启动一个 FakeIo 实例，交错执行 20 对相同的移动和停止请求。`CLAW_MICRODUCK_ROBOTD` 指向可直接运行的程序。跨架构时需使用带匹配 sysroot 的 QEMU 启动脚本并记录仿真条件。

```bash
CLAW_MICRODUCK_ROBOTD="$build/robotd" cargo test --locked -p claw-runtime --features robot \
  --test microduck_action_recovery -- motion_owner_contract::paired_fakeio_bridge_and_facade \
  --ignored --exact --nocapture --test-threads=1
```

`FAKEIO_PAIR` 行按 `pair` 和 `arm` 配对。`bridge` 使用原生 `AgentClient`，`facade` 经过 `RuntimeFacade`、确认和持久化。两臂共享设备会话，检查模型调用为零，按动作身份匹配 `Applied`。移动有效期为 250 ms。停止回复和独立连接的新鲜零意图观测共享 2 秒诊断窗口。分别记录回复和观测时间，保留超时样本与失败日志。实板停止距离和急停效果需要设备测量。

## 只读观测实验

两个终端在同一 Linux 环境的 fsq-claw 根目录运行，分容器时需共享同一个 socket 目录。沿用[构建研究档](#构建研究档)中的 `package` 和 `build`。先在第一个终端启动 FakeIo，记下打印的 Agent socket 路径。这个 socket 与健康巡检的 `--socket` 分开。

```bash
run=$(mktemp -d /tmp/claw-observe.XXXXXXXX)
echo "$run/agent.sock"
"$build/robotd" --fake --no-policy --socket "$run/robotd.sock" --agent-socket "$run/agent.sock"
```

在第二个终端设好 `package`、`build` 和 `AGENT_SOCKET`，等待控制环频率预热后采集。探针通过单独连接串行调用 `agent.observe`。每次新建目录保存轨迹，二进制与记录均放在正式安装目录 `/opt/fsq-claw` 和运行数据目录 `/var/lib/claw-agent` 之外。

```bash
mkdir -p .tmp
trial=$(mktemp -d "$PWD/.tmp/observe.XXXXXX")
probe="$package/bin/microduck_observe"
"$probe" "$AGENT_SOCKET" 20 100 > "$trial/observations.ndjson"
python3 -B tools/embodied/observations.py "$trial/observations.ndjson" --watch loop_hz 45
```

在第二个终端继续[登记轨迹](../../tools/embodied/README.md#登记核对和对比实验)，再用 [FakeIo 空闲目标](../../tools/embodied/README.md#按目标复验一次实验)核对首次确认和后续稳定性。实验结束后在第一个终端按 Ctrl+C 停止 FakeIo。

两个整数依次为计划时隙数（1–4096）和周期毫秒数（20–1000）。45 Hz 是实验条件。实时观察可用 `"$probe" "$AGENT_SOCKET" 100 100 | python3 -B tools/embodied/observations.py - --watch loop_hz 45`。单独开发探针时可用 `cargo build --locked -p claw-device-bridge --example microduck_observe --profile embedded-release`，产物位于 `${CARGO_TARGET_DIR:-target}/embedded-release/examples/microduck_observe`。

连接和单次请求各限 500 ms。启动延迟达到半个周期就跳过该时隙，避免积压后集中补读。遇到 `busy` 或 `observation unavailable` 会记错并等下一个计划时隙。探针退出码 0 表示正常写出结束标记，1 表示运行失败，2 表示参数错误。致命请求错误会尽量保留最后一次耗时。采集质量以[观测分析器](../../tools/embodied/README.md#观测与条件跟踪)的报告为准。

来源 `microduck.fake_io` 适用于上述受控仿真。信号包括关节位置、IMU 角速度与四元数、控制环频率和累计超期数。关节速度仅在源端报告时出现。源端多个连接共用观测序号，跳号本身不足以证明丢帧。设备动作的确认、审计与恢复由宿主执行链负责。

## 固定来源的离线发布构建

在统一验证镜像的 Linux 环境中，从仓库根调用构建入口。先将 `target` 设为与宿主相同的 `aarch64-unknown-linux-gnu` 或 `x86_64-unknown-linux-gnu`。`--source` 指向已包含上述固定提交的本地 Git 仓库，脚本从该提交归档。`--out` 必须不存在或为空，且输出和共享 target 都须在该源码仓库之外。

```sh
export CARGO_TARGET_DIR=/target
export MICRODUCK_AARCH64_SDK=/opt/fsq-deploy-sdk
export MICRODUCK_AARCH64_RUST_SYSROOT=/opt/fsq-deploy-rust
build="/path/to/robotd-build/$target"
python3 -B scripts/build-microduck-robotd.py \
  --source /path/to/microduck \
  --out "$build" \
  --target "$target"
```

脚本复用镜像中的 `fsq-deploy-*` 编译器，只应用 `patches/` 目录的 `robotd-agent.patch`，保留上游原始锁文件和 `release` 配置，通过 `cargo rustc --locked --offline` 构建叶二进制。临时源码路径由固定提交和补丁摘要确定，同一路径已占用时明确拒绝，结束时只清理本次创建的副本。

构建、原锁和 ELF 检查全部通过后才输出 `robotd` 与 `build.json`，后者记录来源、归档、锁、补丁、命令、工具版本和产物身份。检查要求目标架构正确、RUNPATH 为字面量 `$ORIGIN/../lib/claw`、最高 GLIBC 需求不超过 2.31。离线依赖缺失或缓存预算不足仍须单独解决，不能用历史二进制替代本次产物；交叉构建也不证明原生 loader、设备时序或 HIL 通过。

## 离线计时诊断

`robotd-timing.patch` 只用于诊断构建，须在本目录的接管补丁之后应用，并使用独立的 `CARGO_TARGET_DIR`。诊断版按变量是否存在启用探针，`MICRODUCK_TIMING=0` 也会开启，启用后只允许 `--fake`。关闭探针运行对照组前执行 `unset MICRODUCK_TIMING MICRODUCK_TIMING_BODY_US MICRODUCK_TIMING_TAIL_US`。

控制循环最多预分配 4096 条样本。按 20 ms 周期连续采样约覆盖前 81.92 秒。采样缓冲写满后仍更新累计计数和最大值。长程实验以全程漏期数和最坏耗时为准，分位数仅覆盖已保存的完整样本，报告时标注采样范围和丢弃数。缓冲、探针和导出预算的实际大小以诊断构建输出为准。

计划周期的统计窗口从第一次到最后一次 `ticker.tick()` 返回的计划时间，两端均计入；相邻计划时间之间跳过的周期单独计数，最后一次返回之后的周期无法据此推断。每个已开始周期记录计划时间到循环结束的耗时，超过 20 ms 单独计数；未启动的跳过周期也留在分母中。`agent.apply` 提前跳过写入另行计数，这种循环结束时间不能证明写入完成或设备静止。若循环中断而没有结束时间，或本机时钟不满足记录要求，分析结果标为 `unverified`，不报告达标比例。旧版日志没有计划周期总数，也只作为样本查看，不能计算完整周期的达标比例。进程正常关闭且控制循环退出后才会导出数据；时钟值只可在同一进程内比较。

```sh
git apply /path/to/robotd-agent.patch
git apply --check /path/to/robotd-timing.patch
git apply /path/to/robotd-timing.patch
CARGO_TARGET_DIR=/tmp/robotd-timing-target cargo build --locked -p robotd --bin robotd
MICRODUCK_TIMING=1 /tmp/robotd-timing-target/debug/robotd --fake --no-policy --socket /tmp/robotd-timing.sock 2>/tmp/robotd-timing.log
python3 -B /path/to/integrations/microduck/probes/analyze_timing.py /tmp/robotd-timing.log
python3 -B /path/to/integrations/microduck/tests/test_timing_probe.py
python3 -B /path/to/integrations/microduck/tests/test_timing_binary.py /tmp/robotd-timing-target/debug/robotd /tmp
```

通过正常终止让进程写出诊断数据；写入永久挂起或进程被强杀时，缓冲不一定能导出。`test_timing_binary.py` 只在 FakeIo 中分别注入一次已知主体和尾部延迟，用于校验测量位置，不是性能门槛。后续对照应在相同环境中交错运行同一诊断二进制的探针开关，并报告样本和丢失量；控制循环 45 Hz 健康门槛不变。

## MuJoCo 4 无界面物理验证

统一镜像已包含独立的 Python 3.12.16 环境，固定 `mujoco-core==4.0.0` 和 `numpy==2.5.5`，可直接执行以下无头自检。仓库自检要求 Python 至少 3.11，但推荐及复现版本仍是 3.12.16；该下界不表示其他 Python 或包版本已通过本项目验证，不能将这些精确 pin 改写为“及以上”。核心包提供原生物理引擎，无界面验证无需 Studio。

从仓库根运行，挂载源码只读，容器退出即删除：

```sh
image=$(awk '/^# IMAGE-REF:/ {print $3}' docker/verify.Dockerfile)
docker run --rm --network none -v "$PWD:/repo:ro" "$image" /opt/fsq-mujoco4/venv/bin/python /repo/integrations/microduck/tests/test_mujoco4.py
```

统一镜像的唯一构建入口为 `docker/verify.Dockerfile`，同时提供 MuJoCo、原生门禁与双架构部署 SDK：

```sh
docker build --platform linux/amd64 -f docker/verify.Dockerfile -t "$image" .
```

自检同时核对 Python、Python 包和原生引擎版本，实际执行稀疏 Newton 接触求解；可传一个 MJCF 路径验证机器人模型装载。它不证明 `robotd` 与外部 `body_server` 已接通，也不替代机器人接触场景回归或 HIL。旧 `sim-compat.sh` 的当前入口固定使用此环境，并拒绝其他 MuJoCo 版本；验证过程中不安装或降级依赖。

### 球体接触对照实验

从仓库根运行以下命令，每次创建独立目录。两组使用同一球体和平面，积分步长 2 ms，每 5 步观察一次。`--lift` 组在仿真时间 500 ms 将竖直速度设为向上 1 m/s。对照组自然落地。比较两组的 `contacts`，检查观察器能否发现已经满足的条件再次失效。

```bash
mkdir -p .tmp
trial=$(mktemp -d "$PWD/.tmp/contact.XXXXXX")
image=$(awk '/^# IMAGE-REF:/ {print $3}' docker/verify.Dockerfile)
drop() {
  docker run --rm --network none --user "$(id -u):$(id -g)" -v "$PWD:/repo:ro" -v "$trial:/trial" \
    "$image" /opt/fsq-mujoco4/venv/bin/python -B /repo/integrations/microduck/tests/test_mujoco4.py "$@"
}
drop --contact-trace /trial/control.ndjson > "$trial/control.json"
drop --contact-trace /trial/lift.ndjson --lift > "$trial/lift.json"
python3 -B tools/embodied/observations.py "$trial/control.ndjson" --watch contacts 1
python3 -B tools/embodied/observations.py "$trial/lift.ndjson" --watch contacts 1
```

每份 JSON 摘要的 `contact_trace` 记录会话、干预时间与轨迹 SHA-256。实验独立于原来的 500 步自检，`wall_ms` 只统计自检。采样器按本机单调时钟调度，错过时隙仍继续积分。`captured_ms` 使用仿真时间，`latency_us` 包含本次积分、接触更新和读数。先检查采集质量，再比较 `lost` 和 `restored` 事件。两组末帧均可能已经触地。

继续用同一个 `$trial` [登记并对比两组轨迹](../../tools/embodied/README.md#登记核对和对比实验)，再按[抬升目标](../../tools/embodied/README.md#按目标复验一次实验)检查接触恢复时刻。完整的对照组应报告缺少 `lost`，抬升组应匹配四次确认。

# 离线事件回放

使用[开发规范](../../docs/DEV.md#开发工具链)规定的受管 Python，回放与观测分析仅使用标准库。先创建 `.tmp/venv-claw-dev`，以下命令从 `tools/embodied` 目录执行。输入是本地 NDJSON 文件，每行一个由 `claw_api::RuntimeEvent` 序列化的事件。程序不会连接设备或远程服务。`microduck_rl` 使用独立的 Python 3.12.16 环境，不要混用。

`pyproject.toml` 和 `uv.lock` 声明预计支持 Python 3.15 及以上，后续版本仍需实测；推荐及本地/主线 CI 复现版本为 3.15.3，uv 为 0.13.15。本项目没有第三方 Python 运行依赖；此处的版本范围不放宽正式门禁的解释器 pin，也不适用于独立的 Microduck/MuJoCo 环境。

```powershell
$python = '../../.tmp/venv-claw-dev/Scripts/python.exe'
& $python -B embodied.py replay ../../tests/fixtures/embodied/events.ndjson
& $python -B embodied.py evaluate ../../tests/fixtures/embodied/events.ndjson
& $python -B embodied.py skill-draft ../../tests/fixtures/embodied/events.ndjson --device "Microduck" --version "robotd version" --result-source "bench observation"
& $python -B -m unittest discover -s tests
```

找不到文件时先确认当前目录为 `tools/embodied`；Python 版本不对时运行 `& $python --version`，并按开发规范检查对应环境。

`replay` 按输入顺序显示完整事件和评测；`evaluate` 按 thread/request 汇总动作、观察到的序列缺口、重复或乱序，以及最新序号对应的运行状态。动作按序号排列，重复事件不重复计入；迟到事件不会回退状态。`out_of_order` 包含重复和迟到的事件，`duplicates` 单独列出已见过的事件序号。缺口按输入顺序记录，后到事件和快照不会抹去记录，也不证明事件在其他地方不存在。`snapshot` 不是持久事件，但会为后续事件建立序号基准；同序号快照可反映确认后的状态变化。`last_sequence` 只统计事件，不包含快照。`cancelling` 和 `recovery_required` 不是结束状态；即使运行结束，设备安全状态仍为未知。输出含原始工具结果，保存或分享前应自行检查内容。

输入校验覆盖事件信封的身份、序列、状态和 `kind.type`，以及同一 thread/request 的 trace、fingerprint 和非 null run/agent 身份一致性；旧记录中的 null 身份可以由后续记录补充。不验证各类 `kind` 的全部字段，也不替代 Rust 的 serde 校验。

后续 Python 推理实验可以复用 `evaluate` 命令和 `embodied.evaluate` 汇总运行事件，并用上述 unittest 命令回归；`embodied.py` 只处理已有事件，设备动作的成功判据由 Rust 执行层与观测负责。

`skill-draft` 输出到标准输出，不自动安装或写入 Skill 目录。设备、版本和结果来源由使用者提供，并不由程序验证。`review_required` 位于正文：现有加载器拒绝 frontmatter 中的额外字段，也不会把正文中的标记作为审批机制。请人工核对来源、结果和设备观察后再决定是否使用草稿。

`openai_bridge.py` 供真实模型测试驱动使用：它将 Claw 请求转换为 OpenAI Responses，处理工具名称映射，并在有界的进程内缓存中保留续传状态。Sol/Terra 的真实模型回归使用该桥和模拟健康工具；生产 `OpenAIProvider` 的原生 Responses 接入仍待实施。桥的缓存随进程退出而消失，生产配置与凭据管理仍由宿主负责。普通离线回放、评测和仿真测试无需 API key。

## 观测与条件跟踪

`observations.py` 读取一次有限采集的 NDJSON 文件，或用 `-` 读取标准输入。可从 [Microduck FakeIo](../../integrations/microduck/README.md#只读观测实验) 采集，也可复跑 [MuJoCo 球体对照实验](../../integrations/microduck/README.md#球体接触对照实验)。

```bash
python3 -B observations.py /path/to/trace.ndjson
python3 -B observations.py - --watch contacts 1 --progress-every 10 < /path/to/trace.ndjson
```

默认只输出一份 JSON 汇总。第二条命令同时监测 `contacts >= 1` 和采集进度，每个事件立即输出一行 NDJSON，最后一行是带 `condition` 的汇总。两个选项可单独使用。

`--progress-every N` 按计划时隙计数（1–4096）。`event=progress` 给出已处理时隙 `processed_slots`、计划总数 `slots`、累计尝试、有效帧、缺槽、错误、重读和超期次数，以及当前时隙耗时 `slot_latency_us`。跨过多个报告点时合并输出一次。流结束时补报尾批，有结束标记时计入尾部缺槽，末槽缺测时耗时为 `null`。中断时进度只算至最后一次尝试，最终汇总按完整计划计算缺槽。

`--watch` 首次确认时输出 `met` 或 `unmet`，已满足后失效为 `lost`，再次满足为 `restored`。事件保留来源、会话、确认序号、首帧与确认帧的时隙和源时间。初次满足可能来自初始状态。观测只描述对应时间的条件，动作归因、完成确认和重试仍由原执行链负责。

判定须有连续两个时隙给出相同判断，两次都在各自时隙结束前或结束时返回，源时间递增且间隔小于两个周期。空值、缺槽、读错、重复采集与超期均打断连续证据。`condition.state` 取最后一个时隙的确认结果，缺少结束标记或尾部证据不足时为 `unknown`。流中断前已输出的事件只作历史记录，静默期间不会产生新的时效保证。

在 `microduck.fake_io` 轨迹中，`loop_hz` 首次非零读数之前的零值计入 `warmup_samples`，跳过频率极值和阈值判定。全程预热的采集仍可为 `complete`，频率条件为 `unknown`，无法据此比较。首次非零读数之后的零值按实测频率处理。

### 采集格式与退出码

```jsonl
{"schema":"claw.observations.v1","source":"lab.example","slots":3,"period_ms":10}
{"slot":0,"started_us":32,"latency_us":230,"session":"a","sequence":1,"captured_ms":10,"signals":{"contacts":1,"position_m":[0,0,0.049]}}
{"slot":1,"started_us":10012,"latency_us":510,"session":"a","sequence":4,"captured_ms":20,"signals":{"contacts":1,"position_m":[0,0,0.048]}}
{"slot":2,"started_us":20100,"latency_us":310,"error":"busy"}
{"end":true}
```

- 每行最多 16 KiB，1–4096 个时隙，周期 1–60000 ms。源与会话名最长 128 字符。同次采集保持会话固定，`sequence` 严格递增，允许其他读者占用中间序号。源时间回退、重复键和结束标记后的记录都会触发输入错误。
- `slot` 从 0 起算。`started_us` 是距采集起点的本地单调时间，`latency_us` 是本次尝试耗时，失败也纳入分位数。`captured_ms` 只在源时钟内比较。每次采集最多 64 个信号，每个名称最多 64 字符。数值须有限，向量维度固定且上限为 128，空数组或 `null` 表示缺测。
- `attempts` 统计尝试，`samples` 统计去除错误和重复时间戳后的帧，信号各自统计有效值。`missing_slots`、`rpc_errors`、`repeated_captures` 和 `late_slots` 分别记录缺槽、错误、重读与超期。上例曾确认接触，末尾读错，报告为 `degraded`，条件为 `unknown`。
- 退出码 0 要求 `status=complete`，启用跟踪时还要求最终条件为 `met`。降级、中断、条件未满足或未知返回 1。参数、格式或文件错误返回 2。中断时保留完整记录可供分析，截断的 JSON 行按格式错误处理。

### 原生 monitor 时间分析

Rust `microduck_observe --monitor` 的被动订阅轨迹使用独立的 `claw.monitor.v1` 格式，显式选择以下入口：

```bash
python3 -B observations.py /path/to/monitor.ndjson --monitor
```

首行必须只含 `schema=claw.monitor.v1` 和计划帧数 `frames`（1–4096）。每帧只含 `captured_ns`、`received_ns`、`ready_ns`、`loop_hz` 和 `loop_missed`，结束行为 `{"end":true}`。时间戳为非负 64 位整数，源时间须严格递增且大于零，每帧满足 `captured_ns <= received_ns <= ready_ns`，下一帧接收时间不得早于上一帧的 ready 时间。`loop_hz` 须为有限非负数；`loop_missed` 是不可回退的累计 64 位超期计数。沿用每行 16 KiB、重复键和结束后数据的校验。

汇总保留 `schema=claw.monitor.v1`，输出 `samples`、`missing_frames`，以及四组纳秒分位数 `p50`、`p95`、`p99`、`max`：`captured_to_received_ns` 是源时间至完整帧接收的差值，`received_to_ready_ns` 是接收后至解析校验就绪的差值，`captured_to_ready_ns` 是前两者之和，`capture_interval_ns` 是相邻源时间差。`loop_hz` 给出样本数和极值，包含启动时的零值；`loop_missed` 给出 `first`、`last` 和采集期间的 `increase`，不累加各帧的累计值。无样本的统计量为 `null`，只有一帧时没有采集间隔。

有结束标记时必须恰好收到计划帧数，否则返回格式错误；缺少结束标记时，完整记录仍可分析，`status=interrupted`，即使帧数已经达到计划值。退出码沿用 0（完整）、1（中断）、2（格式、参数或文件错误）。`--monitor` 不支持 `--watch` 或 `--progress-every`。Python 调用使用 `analyze_monitor(stream, *, digest=None)`；原有 `analyze` 和 `trials.py` 只接受 `claw.observations.v1`。原生订阅时间用于分析采集链路，不作为动作完成、阈值条件或 trials 实验证据。

## 登记、核对和对比实验

每次采集使用独立文件名，同一组实验放在一个目录。运行[球体接触对照实验](../../integrations/microduck/README.md#球体接触对照实验)后，在仓库根目录继续使用刚才的 `$trial`。两次登记都引用采集时保存的标准输出 JSON，工具会核对引擎版本、会话和原始轨迹摘要，保留抬升时刻。

```bash
for run in control lift; do
  python3 -B tools/embodied/trials.py record "$trial/$run.ndjson" --scenario sphere-drop \
    --environment mujoco4 --build "$trial/$run.json"
done
python3 -B tools/embodied/trials.py list "$trial"
python3 -B tools/embodied/trials.py compare "$trial/control.ndjson" "$trial/lift.ndjson" --watch contacts 1
```

使用[离线包](../../integrations/microduck/README.md#构建研究档)运行宿主时，登记参数为 `--build "$package/artifact-manifest.json" --artifact "$package/bin/claw"`。保留完整包和上一级目录的构建报告。`record` 会按档位核对宿主、网关、私有 SQLite、研究档采样器和各份报告的 SHA-256，并检查目标架构、feature、profile 和适配器声明是否一致。收据保留清单摘要，归档时一并保存原清单。

也可绑定 CI 的 `artifact-manifest.json` 和对应产物，或绑定 `build-microduck-robotd.py` 输出的 `build.json` 和 `robotd`。登记时校验提交身份、锁文件摘要格式、产物文件名、字节数和 SHA-256。下面沿用[只读观测实验](../../integrations/microduck/README.md#只读观测实验)的 `$trial`，令 `$build` 指向该次采集使用的 [robotd 构建目录](../../integrations/microduck/README.md#固定来源的离线发布构建)。

```bash
python3 -B tools/embodied/trials.py record "$trial/observations.ndjson" --scenario idle \
  --environment bench-a --build "$build/build.json" --artifact "$build/robotd"
```

- `microduck_observe` 只产出 `microduck.fake_io`。来自独立硬件采集器的 `microduck.hardware` 轨迹还需 `--device DEVICE_ID --calibration FILE`。登记保存设备标识及非空校准文件摘要。设备来源、校准有效性和实际装载的二进制由实验人员核实。
- `record` 在轨迹旁以硬链接原子创建同名 `.trial.json` 收据，重复登记会报错。归档时成对保留原文件名。清单和二进制在登记时读取，之后 `list` 和 `compare` 只读本地轨迹与收据，重新校验元数据、收据校验和及轨迹字节。摘要用于发现文件变化，来源认证另需签名或可信采集证据。
- `list` 仅列当前目录，任一记录损坏即报错。`compare` 需要不同会话、相同场景、环境、周期与时隙数，完整采集且末尾条件已确认，源时间间隔须小于两个周期。FakeIo 可与同条件硬件对照，两份硬件记录还需设备和校准一致。球体实验只与球体实验比较。
- 退出 0 表示操作成功。可比时 `delta` 为候选减基准的失效和恢复次数，双方最终都为 `met` 也可有差值。不可比时退出 1，JSON 给出 `reasons` 和 `delta=null`。输入或文件错误退出 2，诊断写入标准错误。

## 按目标复验一次实验

采集前选定目标文件，使用 UTF-8 编码的 `claw.goal.v1` JSON，最大 64 KiB。登记后用 `check` 从原始轨迹重算所有确认事件，逐个核对顺序与允许的时隙。输出带 `goal_sha256`、轨迹摘要和构建信息。归档时一并保存目标原件、轨迹和收据，已有的 `claw.trial.v1` 收据可直接复验。

在仓库根目录执行下面的命令。`$trial` 沿用球体实验的登记目录。[抬升目标](goals/sphere-lift.json)要求依次确认未接触、接触、失去接触和恢复接触。把输入换成 `control.ndjson` 可看到对照组缺少 `lost` 事件。

```bash
python3 -B tools/embodied/trials.py check "$trial/lift.ndjson" --goal tools/embodied/goals/sphere-lift.json
```

[FakeIo 空闲目标](goals/fake-io-idle.json)沿用[只读观测实验](../../integrations/microduck/README.md#只读观测实验)采集并按上文登记的 `observations.ndjson`。目标要求 20 个时隙、周期 100 ms，前两帧均达到 45 Hz，此后没有确认的失效。冷启动时若前几帧仍在预热，首次确认会超窗。保留原记录，预热后另开目录采集。

```bash
python3 -B tools/embodied/trials.py check "$trial/observations.ndjson" --goal tools/embodied/goals/fake-io-idle.json
```

目标的 `source`、`scenario`、`period_ms` 和 `slots` 必须与收据一致。`signal` 是标量，`at_least` 是包含等号的下限。`events` 列出整段轨迹中应出现的全部确认事件。时隙从 0 开始，窗口 `earliest_slot` 到 `latest_slot` 包含两端，以连续两帧中的第二帧为准。例如抬升目标在第 70 到 72 槽允许确认恢复，即使最终都恢复，第 73 槽才确认也会报 `outside_window`。源时间只用于检查采集连续性，跨会话对齐使用时隙。

| 退出码 | 结果 | 含义 |
|---|---|---|
| 0 | `matched` | 所有确认事件按顺序落入窗口，末尾条件已确认 |
| 1 | `mismatch` | 首处差异见从 0 开始的 `index`、`expected`、`observed` 和 `reason` |
| 1 | `inconclusive` | 采集不全、信号缺失、全程预热、源时间断档或尾部未确认 |
| 2 | 标准错误 | 目标无效、元数据不符、文件读取失败或收据校验失败 |

`compare` 也会按基准和候选分别报告 `incomplete`、`signal_missing`、`warmup`、`capture_gap` 或 `unconfirmed_tail`。目标只检验已确认的观测变化。短暂的单帧偏移可能达不到双帧确认条件。设备动作结果、物理任务达成和安全停机需要各自的执行与实测证据。

## Rust 网关与官方仿真联调

在 Linux 隔离环境中，从 `tools/embodied` 目录提供三个可执行文件的绝对路径。默认模式占用本地端口 18585，依次启动正常与强制不健康的 `robotd --fake --no-policy` 和真实宿主、网关，结束时关闭并等待全部子进程。它检查诊断巡检、非空 Assistant、SSE 身份与序号、ACK 后的持久 Completed 状态和同请求重放，并确认诊断模式拒绝在线模型、模型调用为零。`--inspection-only` 保留为兼容参数。以下命令使用已按开发规范创建的 Linux Python 环境。

```bash
../../.tmp/venv-claw-dev/bin/python -B smoke_gateway.py /path/to/claw /path/to/claw-gateway /path/to/robotd
```

在线路径使用独立的 FakeIo daemon，宿主、网关和脚本处于同一受限服务组。提供该 daemon 的 socket 以及带 `headless` feature 的宿主和网关：

```bash
../../.tmp/venv-claw-dev/bin/python -B smoke_gateway.py --agent-robot-socket /work/daemon/robot.sock /work/claw /work/claw-gateway
```

该模式分别启动普通和流式 Agent 实例，配置与数据目录在启动前冻结。受控 HTTP 模型使用现有 Responses 转换器，检查 `max_tokens=512` 的配置上限、32768 context window 和 2 秒配置期限；覆盖文字、规划、64/128 合成 PNG、空结果、错误协议、超时、超帧图片及未授权 thread。文字和图片必须只投影一次，拒绝的输入不得调用模型，重放不得重新调用模型。这些配置是软件夹具参数，不代表真实模型的速度或能力。当前 `HostProvider` 将完整 socket 结果投影为单个 `StreamChunk`；该检查不证明上游 SSE 流式传输。超时检查只证明本地上游连接关闭，不证明远端生成已停止。

在线模式要求核心返回 `online_allowed=true`，不使用 diagnostic 绕过。Docker 服务组使用 `--memory 128m --memory-swap 128m --cpus 1 --pids-limit 64` 和 `FSQ_RESOURCE_PROFILE=restricted`，daemon 位于另一组；共享测试卷并使用 `--pid host --cgroupns host`。跨组核对还需要只读可见的完整 cgroup 挂载。当前 Docker 的 cgroup v1 共同祖先/OOM 边界无法由核心确认，即使单容器限额已生效也会拒绝在线检查；完整在线验收须在可确认这些边界的 cgroup v2 环境执行。失败记录不能当作模型实际执行证据。

用相同产物执行长程验证。输出目录必须不存在，两套实例就绪后计时。脚本记录健康与强制不健康、ACK、重放、RSS、累计 CPU、数据库及 WAL 大小和请求延迟分位数。设备周期耗时另行测量。

```bash
../../.tmp/venv-claw-dev/bin/python -B soak_microduck.py /path/to/claw /path/to/claw-gateway /path/to/robotd /path/to/output --duration 3600 --interval 10
```

## 共享预算与模拟语音短测

`resource_suite.py` 通过标准输入连接 Rust `resource_probe`。该测试入口使用实际 `RuntimeServices`、`RuntimeController` 和 `RuntimeFacade`；模型和音频是替身。probe 的压力配置显式设为 8 个执行、16 个等待，生产默认仍可采用更严格的 4 个执行。先为当前源码构建 `cargo build --locked -p claw-runtime --example resource_probe`，然后从仓库根目录执行，输出目录必须是 `.tmp` 内不存在的目录：

```bash
python -B tools/embodied/resource_suite.py smoke --binary /path/to/resource_probe --output .tmp/resource-smoke
python -B tools/embodied/resource_suite.py voice --binary /path/to/resource_probe --output .tmp/resource-voice
python -B tools/embodied/resource_suite.py overload --binary /path/to/resource_probe --output .tmp/resource-overload
python -B tools/embodied/resource_suite.py restart --binary /path/to/resource_probe --output .tmp/resource-restart
```

短测记录 Rust 返回的请求身份和状态，并检查模拟语音分段、旧回合和分别确认播放停止。模拟音频不代表真实识别、合成、麦克风或扬声器性能。probe 只有一个标准输入通道，不能用它证明实际独立控制通道在拥塞时可用。输出保留首错和 probe 的标准错误；失败目录不可复用。

`recovery` 子命令注入替身读故障，检查同一 Rust kernel 的实际隔离和周期探测；稳定过程中再注入一次探测故障，确认命中后从第二次解除起等待至少 60 秒，恢复后再次执行并核对重放。用 `--fixture queryable` 或 `--fixture unqueryable` 分别选择两种替身。它不能代替 24 小时测试。

`restart` 在不连接设备的替身上记录一次模拟副作用，强杀测试 probe，再重新打开同一个测试根，检查原请求身份和持久效果日志。`--fixture queryable` 和 `--fixture unqueryable` 可分别测试两种替身；当前两者重启后都无法查询旧动作。独占锁防止两个 probe 同时写入，日志不会截断；这些日志只证明模拟副作用发生，不证明动作已完成。

`load` 固定每秒提交一次、持续十分钟，需提供冻结源码清单及对应的 Cargo.lock、`.tmp` 下的本地控制 socket、控制 daemon 的摘要，以及能将 probe 直接放入独立 cgroup 的启动器；先按部署环境建立相应 cgroup。控制进程身份从 Unix socket 的 peer credentials 获取，不能手填 PID。示例中的路径和组名需替换为实际值：

```bash
FSQ_PROBE_STORAGE_VOLUME_BYTES=1003896832 FSQ_PROBE_STORAGE_BACKUP_BYTES=467025920 python -B tools/embodied/resource_suite.py load --binary /path/to/resource_probe --output .tmp/resource-load --data-root .tmp/actor/run --fs-nonce <actor-fs-nonce> --storage-volume-bytes 1003896832 --storage-backup-bytes 467025920 --manifest /path/to/source-manifest.json --lock /path/to/frozen/Cargo.lock --control-socket .tmp/robotd.sock --control-sha256 <daemon-sha256> --profile full --launcher-json '["cgexec","-g","cpu,memory:claw-agent"]'
```

程序读取实际 cgroup 和父组的约束，CPU 或内存组未隔离、有效内存上限不符合配置时不开始负载。`restricted` 对应 128 MiB，`full` 对应 256 MiB。三组基线与候选运行结束后，用 `compare --baseline` 和 `--candidate` 各提供三个 `summary.json` 路径进行配对比较。相对检查失败时总体为 `failed`；相对检查通过但缺少已冻结的绝对 p99 目标时，总体为 `unverified`。

报告保留实际运行实例返回的存储配置，旧版本未提供的字段不补默认值。当前负载只检查原有容量预算，不验证逐库 WAL 限额或备份读写限制是否生效；摘要将这两项执行证据标为 `unknown`。

历史版没有 probe 和资源投影时，使用两版共有的 HTTP 健康巡检做性能对照。分别预启动基线和候选的真实宿主、网关与正常 FakeIo daemon，准备新实例目录；两边的 `config.toml` 均设置上面的 8 个 Agent 并发、请求保留 2/30 天和记忆上限 2，分别记录文件摘要。候选可根据实际文件系统收紧存储预算，不把这些旧版没有的字段补成虚假的观测值。PID JSON 只包含三个不同的正整数，键为 `host`、`gateway`、`robotd`，由启动程序产生；驱动会重新核对进程可执行文件摘要、工作目录、socket peer 和资源组。两版使用同一驱动、同一 daemon 和相同 cgroup 限制；旧版不提供的运行时预算和维护字段记录为 null，不推断它们的值。

```bash
python -B tools/embodied/resource_suite.py http600 --role baseline --pids-json .tmp/baseline-pids.json --data-root .tmp/baseline-instance --fs-nonce <baseline-fs-nonce> --port 18585 --host-sha256 <baseline-host-sha256> --gateway-sha256 <baseline-gateway-sha256> --robotd-sha256 <daemon-sha256> --manifest /path/to/baseline-manifest.json --lock /path/to/baseline-Cargo.lock --profile full --output .tmp/baseline-load-1
python -B tools/embodied/resource_suite.py http600 --role candidate --pids-json .tmp/candidate-pids.json --data-root .tmp/candidate-instance --fs-nonce <candidate-fs-nonce> --storage-volume-bytes 1003896832 --storage-backup-bytes 467025920 --port 18585 --host-sha256 <candidate-host-sha256> --gateway-sha256 <candidate-gateway-sha256> --robotd-sha256 <daemon-sha256> --manifest /path/to/candidate-manifest.json --lock /path/to/candidate-Cargo.lock --profile full --output .tmp/candidate-load-1
python -B tools/embodied/resource_suite.py compare-http --baseline .tmp/baseline-load-{1,2,3}/summary.json --candidate .tmp/candidate-load-{1,2,3}/summary.json
```

各运行独立持续 600 秒，每秒到达一个请求，至少 570 个须受理并完成、确认和同身份重放；不得把旧闭环 soak 结果当作固定到达的基线。比较器分别检查提交、从提交到终态可见、确认和重放四段的精确 p99，每组候选不得超过对应基线的 110%。当前尚无可读取且已冻结的绝对 p99 目标；相对检查通过时总体为 `unverified`，相对检查失败时为 `failed`，两者均为 `passed=false`。两版的源码清单、锁文件和宿主摘要分别留证，锁文件允许不同；这只说明共同 HTTP 巡检路径，不代表模型或语音延迟。上述命令只是显式启动方式，默认不会运行十分钟测试。

使用 Docker 时，让控制器、假控制服务和 Agent 分别处于独立容器；仅 Agent 设置 `--memory 256m --memory-swap 256m --cpus 1 --pids-limit 64`（`restricted` 将两处内存值改为 `128m`）。控制器和 Agent 使用 `--pid host --cgroupns host`，并把同一个新测试卷挂在相同的 `/work` 路径；卷内只放这次脚本、锁文件、probe 与独立 `.tmp` 数据。控制器只读挂载准备好的 Linux Docker CLI，并挂载本机 Docker socket。启动参数示例为 `--launcher-json '["docker","--host","unix:///var/run/docker.sock","exec","-i","<agent-container-id>"]' --agent-container-id <agent-container-id>`，其中 ID 是 `docker inspect` 给出的完整 64 位 ID。驱动会将 Rust ready 中的 PID 与容器、`/proc` 可执行文件摘要、启动时间和 cgroup 核对；强杀使用该进程的 pidfd，不把 Docker 客户端 PID 算作 Agent。实际资源组不具备 1 CPU、64 进程、零 swap 和对应内存上限时，测试会拒绝运行。

每轮实验 trace 流式写入测试输出目录中的 `events.jsonl.gz`，正常轮询只保留状态或身份变化，同时累计全部轮询次数和延迟。trace 压缩上限为 16 MiB，另有受限子进程输出、摘要和效果日志；触顶即失败并保留首错。摘要包含 trace 的 SHA-256；把摘要和必要首错复制到证据目录，完整 trace 保留在测试卷。正常音频数据不会写入 trace。

`recovery24` 使用与 `load` 相同的隔离、源码和控制进程参数，显式调用后才开始真实 24 小时测试。计划以种子 47 预先排列两类读依赖替身，各注入 3 次故障；每次核对实际命中、至少 60 秒稳定及恢复后的新请求，并在每两次恢复后按 Rust RestartBudget 执行一次受限重启。故障命中、恢复和重启分别计数；任何未命中、恢复不完整、许可拒绝、采样缺失或时钟不足 24 小时都会失败。该入口目前不覆盖完整的正常负载、过载和维护阶段，即使读依赖恢复全部通过，总体仍为 `unverified`。它不证明物理动作恢复。

1,000 次确定性交错与 24 小时真实墙钟分开登记；当前没有对应的执行入口，不能把计划当作结果。计划函数接受种子 4701 和 4702 排列替身，单次 `recovery` 仍通过 `--fixture` 显式选择；这不表示已经运行种子测试。正式长测尚未运行。

`soak1h` 驱动预先启动的两组真实 Rust 宿主和网关，每组每秒提交一次巡检请求，持续一小时；同时每分钟建立一次缓慢读取的 SSE 订阅，并核对重连快照。该检查证明缓慢订阅和快照恢复，不能单凭少量读取证明 TCP 发送缓冲已被填满。每十秒记录两套假控制服务的原始健康状态、周期频率、进程资源和数据库大小；结束时要求实际维护完成次数增长，实时库中的长期记忆、请求和图运行各有两行。实际负载与慢订阅仍需在冻结产物上验收。

先在控制服务所在组外的独立进程中启动模型替身，准备新的 `.tmp` 目录：

```bash
python -B tools/embodied/resource_suite.py model-stub --port 18200 --output .tmp/resource-model-stub
```

启动两组使用 FakeIo 的 robotd、宿主和网关。宿主与网关各自在受限资源组中，robotd、模型替身和驱动位于资源组外；各宿主应加载 `agent.max_concurrent_runs=8`、`runtime.resources.active_tasks=8`、`runtime.resources.waiting_tasks=16`、`runtime.max_terminal_requests=2`、`runtime.terminal_retention_days=30` 和 `memory.max_entries=2`。让网关的 `FSQ_GATEWAY_MODEL_URL` 指向 `http://127.0.0.1:18200/model`，`FSQ_GATEWAY_MODEL_SOCKET` 与其宿主的 `--model-socket` 指向同一个私有 Unix socket。使用现有格式的 PID JSON，包含 `normal`、`unhealthy` 两组各自的 `robotd`、`host`、`gateway` 进程；各假控制服务的 socket 位于对应实例数据目录下的 `robot.sock`。正常实例健康值须为 true，强制异常实例为 false，两者原始周期频率均须至少 45 Hz。

```bash
python -B tools/embodied/resource_suite.py soak1h --pids-json .tmp/resource-pids.json --data-root .tmp/resource-instances --normal-fs-nonce <normal-fs-nonce> --unhealthy-fs-nonce <unhealthy-fs-nonce> --storage-volume-bytes 1003896832 --storage-backup-bytes 467025920 --normal-port 18100 --unhealthy-port 18101 --model-port 18200 --host-sha256 <host-sha256> --gateway-sha256 <gateway-sha256> --robotd-sha256 <robotd-sha256> --manifest /path/to/source-manifest.json --lock /path/to/frozen/Cargo.lock --profile full --output .tmp/resource-soak1h
```

脚本会核对当前进程、实际加载的配置、源码清单与锁文件、cgroup 和维护计数；任一检查失败即保留首错并停止提交新请求。已有请求在退出前等待结果。`full` 和 `restricted` 分别要求实际组上限 256 MiB 和 128 MiB；无法确认隔离时不会开始正式负载。所有数据均来自替身，不代表设备上的语音识别、语音合成或板端性能。

正式负载的 Actor 数据根须位于带 nonce 标记的独立 1 GiB ext4 文件系统；控制器 trace 和编译缓存位于文件系统外。一小时的两个 Actor 各用独立文件系统。上面的数值来自一次实测可用空间，重新格式化新文件后必须重新测量；只可收紧 volume 和 backup/temp 上限，并保留实际至少 128 MiB。`FSQ_PROBE_STORAGE_*` 必须设置在真正启动 probe 的 Agent 环境中；脚本核对 ready 中的实际值、分类总和和文件系统，并每分钟按需读取同实例账本。忙时明确记录 busy，不把它写成零值。

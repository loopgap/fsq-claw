# 离线事件回放

使用 Python 3.15.2；无需第三方包。输入是本地 NDJSON 文件，每行一个由 `claw_api::RuntimeEvent` 序列化的事件。程序不会连接设备或远程服务。

```powershell
python embodied.py replay ../../tests/fixtures/embodied/events.ndjson
python embodied.py evaluate ../../tests/fixtures/embodied/events.ndjson
python embodied.py skill-draft ../../tests/fixtures/embodied/events.ndjson --device "Microduck" --version "robotd version" --result-source "bench observation"
python -B -m unittest discover -s tests
```

`replay` 按输入顺序显示完整事件和评测；`evaluate` 按 thread/request 汇总动作、观察到的序列缺口、重复或乱序，以及最后观察到的运行状态。缺口按输入顺序记录，不证明事件在其他地方不存在。`snapshot` 是传输快照，不当作持久事件补齐缺口。`cancelling` 和 `recovery_required` 不是结束状态；即使运行结束，设备安全状态仍为未知。输出含原始工具结果，保存或分享前应自行检查内容。

输入校验覆盖事件信封的身份、序列、状态和 `kind.type`，以及同一 thread/request 的 trace 与 fingerprint 一致性；不验证各类 `kind` 的全部字段，也不替代 Rust 的 serde 校验。

`skill-draft` 输出到标准输出，不自动安装或写入 Skill 目录。设备、版本和结果来源由使用者提供，并不由程序验证。`review_required` 位于正文：现有加载器拒绝 frontmatter 中的额外字段，也不会把正文中的标记作为审批机制。请人工核对来源、结果和设备观察后再决定是否使用草稿。

## Go、Rust 与官方仿真联调

在 Linux 隔离环境中提供三个可执行文件的绝对路径。脚本占用本地端口 18585，启动模型替身和两个 `robotd --fake --no-policy` 进程，并在结束时关闭进程。它检查在线模型转发、离线巡检、SSE、ACK 和请求重放。

```bash
uv run --locked --python 3.15.2 python -B smoke_gateway.py /path/to/claw /path/to/gateway /path/to/robotd
```

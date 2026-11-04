# Microduck robotd Agent socket 实验补丁

这个补丁针对官方 Microduck commit `d13be2c1a2f4b1e0b0e499b08b92f870518b1384`。它处于开发验证阶段，只允许 `robotd --fake --agent-socket ...`；代码拒绝在真实机器人或 MuJoCo 模式打开 Agent socket。该限制不能替代设备鉴权、独立急停或真实设备验证。

将 `robotd-agent.patch` 应用于该版本的干净源码副本，在 Linux 上使用原始 `Cargo.lock` 构建。测试必须使用 `--fake`：

```sh
git apply --check /path/to/robotd-agent.patch
git apply /path/to/robotd-agent.patch
cargo test --locked -p robotd --bin robotd agent::tests
cargo build --locked -p robotd
python3 /path/to/integrations/microduck/test_fake_socket.py /path/to/target/debug/robotd
```

联调脚本自行启动 `robotd --fake --no-policy`，在临时目录创建两个 Unix socket 并在结束时关闭进程；不要向脚本传入其他程序。

`--socket` 是已有人工控制接口；手柄、App 和有访问原 socket 权限的其他客户端同属一个受信来源集合，代码不识别具体客户端。人工动作的请求与通知都会撤销 Agent 租约并锁定 Agent 控制。原 socket 的 `robot.stop` 仍可独立使用；`agent.release_manual` 请求解除人工锁定并清零速度，但不会授予 Agent 新租约。原 socket 的访问控制和其他服务转发路径必须在部署前核验；两个 socket 本身不提供身份认证。Agent socket 沿用上游 `0660`，仅供受控测试环境。

Agent socket 是每行一个 JSON-RPC 2.0 对象；请求 id 为非负整数，响应原样返回 id，帧上限 65536 字节。每个客户端必须在同一连接内使用：

- `agent.observe`：返回 `session`、`observation`、`captured_ms` 和官方 `robot.state` 帧；`captured_ms` 是传感器读取时的 Linux 单调时钟毫秒，读取失败、超时或过期时返回错误。FakeIo 的数据只是假体数据。
- `agent.acquire`：返回 `session`、`lease` 和 `expires_ms`；只有一个连接可持有租约。手动锁定时拒绝。
- `agent.move`：发送 `action_id`、`session`、`lease`、`sequence`、`deadline_ms`、`observation`、`vx`、`vy`、`vyaw`。序号严格递增，接收前检查会话、租约、截止时间和观测；控制周期写入前再次检查。初版测试使用租约 1000 ms、观测与截止时间最多 250 ms、各速度分量绝对值不大于 0.25，这些不是设备安全限值。
- `agent.stop`：发送 `action_id`、`session`、`lease`、`sequence`、`deadline_ms`，清零速度并撤销租约。断线也撤销。结果的 `accepted: true` 只说明请求被接收并写入意图，不证明控制周期完成、物理静止或紧急停止。其他动作返回 unavailable；不能自动重放。

应用前控制周期与人工撤销共用锁：在途写入先完成，接管使已读过的旧 Agent 快照失效。FakeIo 的串行结果不能证明硬件执行时间或机械停止距离；总线写入挂起时也不能承诺接管延迟。该补丁需独立审查、控制环性能评估、设备 ACL 验证和匹配设备、固件及校准的 HIL 才可考虑移除 `--fake` 限制。

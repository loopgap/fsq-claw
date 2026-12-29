# Microduck 离线入门

本文是完整的离线演练：使用 Linux、Python 标准库和官方 `robotd` 的 FakeIo，不连接设备，也不启用运动。FakeIo 结果不能作为真机验收。入口见根 [README](../README.md#嵌入式与-microduck)。

## 准备与启动

先按[研究档构建说明](../integrations/microduck/README.md#构建研究档)使用 `--microduck` 构建宿主、网关和私有库，准备同架构的 `robotd`。在输出目录 `microduck/<target>/` 中运行下列命令，将 `ROBOTD` 替换为程序的绝对路径。这里的 socket 目录是临时的，运行记录和已有配置仍按 fsq-claw 的配置路径保存。

```bash
ROBOTD=/absolute/path/to/robotd
CLAW_DIR="$(mktemp -d /tmp/claw.XXXXXXXX)"
export FSQ_GATEWAY_SOCKET="$CLAW_DIR/runtime.sock"
export FSQ_GATEWAY_PRINCIPAL=operator
read -r -s -p '设置网关 Bearer token：' FSQ_GATEWAY_TOKEN; printf '\n'
export FSQ_GATEWAY_TOKEN

"$ROBOTD" --fake --no-policy --socket "$CLAW_DIR/robotd.sock" &
robotd_pid=$!
for _ in {1..100}; do
  [ -S "$CLAW_DIR/robotd.sock" ] && break
  kill -0 "$robotd_pid" 2>/dev/null || break
  sleep 0.1
done
if [ -S "$CLAW_DIR/robotd.sock" ] && kill -0 "$robotd_pid" 2>/dev/null; then
  ./bin/claw serve --socket "$FSQ_GATEWAY_SOCKET" --principal "$FSQ_GATEWAY_PRINCIPAL" \
    --microduck-socket "$CLAW_DIR/robotd.sock" &
  claw_pid=$!
  env -u FSQ_GATEWAY_MODEL_SOCKET -u FSQ_GATEWAY_MODEL_URL -u FSQ_GATEWAY_MODEL_TOKEN \
    FSQ_GATEWAY_LISTEN=127.0.0.1:49271 ./bin/claw-gateway &
  gateway_pid=$!
else
  printf 'robotd 未就绪；检查 ROBOTD 路径和进程输出。\n' >&2
fi
```

## 提交请求并读取结果

在同一终端运行下面的示例。它先检查 `/v1/runtime`，再提交 `microduck health`、读取最终结果，最后发送 ACK。`completed_pending_ack` 表示结果等待接收确认，不代表设备健康；请查看结果里的 `healthy` 和 `reason`。

```bash
python3 - <<'PY'
import json, os, time, urllib.error, urllib.request, uuid

def request(path, body=None, method=None):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(
        'http://127.0.0.1:49271/v1/' + path, data=data, method=method,
        headers={'Authorization': 'Bearer ' + os.environ['FSQ_GATEWAY_TOKEN'],
                 'Content-Type': 'application/json'})
    with urllib.request.urlopen(req, timeout=5) as response:
        return json.load(response)

try:
    robotd_socket = os.path.join(os.path.dirname(os.environ['FSQ_GATEWAY_SOCKET']), 'robotd.sock')
    if not os.path.exists(robotd_socket):
        raise SystemExit('找不到 robotd socket；检查 ROBOTD 路径和进程输出。')

    for _ in range(100):
        try:
            runtime = request('runtime')
            break
        except urllib.error.HTTPError as error:
            if error.code != 502:
                raise
        except urllib.error.URLError:
            pass
        time.sleep(0.1)
    else:
        raise SystemExit('无法连接宿主；检查三个进程、socket 路径和网关日志。')

    print('宿主信息：', json.dumps(runtime, ensure_ascii=False))
    if 'microduck' not in runtime:
        raise SystemExit('宿主未绑定 Microduck；检查 --microduck-socket。')
    command = {'thread_id': runtime['thread_id'], 'request_id': str(uuid.uuid4()),
               'user_message': 'microduck health',
               'snapshot_fingerprint': runtime['snapshot_fingerprint'], 'agent_id': None}
    print('提交内容：', json.dumps(command, ensure_ascii=False), flush=True)
    run_id = request('runs', command)['run_id']
    print('run_id：', run_id, flush=True)
    for _ in range(300):
        result = request('runs/' + run_id)
        if result['state'] == 'completed_pending_ack':
            messages = result.get('messages') or []
            if not messages:
                raise SystemExit('没有可读取的最终回复：' + json.dumps(result, ensure_ascii=False))
            print('最终结果：', messages[-1]['content'], flush=True)
            request('runs/' + run_id + '/ack', method='POST')
            print('已发送 ACK；请根据结果中的 healthy 和 reason 判断健康状态。')
            break
        if result['state'] in ('failed', 'cancelled', 'waiting_confirmation', 'recovery_required'):
            raise SystemExit('运行未完成：' + json.dumps(result, ensure_ascii=False))
        time.sleep(0.1)
    else:
        raise SystemExit('等待超时；用上面的 run_id 查询状态，不要直接新建请求。')
except urllib.error.HTTPError as error:
    raise SystemExit(f'网关返回 HTTP {error.code}：{error.read().decode(errors="replace")}')
except urllib.error.URLError as error:
    raise SystemExit(f'无法连接网关：{error.reason}')
except TimeoutError:
    raise SystemExit('请求超时；请保留已显示的请求内容和 run_id 以便查询或重试。')
PY
```

## 排错与收尾

- 重复提交同一次请求时必须保留原 `request_id` 和全部请求内容。
- HTTP 401 核对 token；403 核对操作者身份；502 核对宿主进程、socket 和两个进程的账户。
- 示例结束后，确认进程仍运行时执行 `kill "$gateway_pid" "$claw_pid" "$robotd_pid"`；不要把临时 socket 目录当作运行记录的备份。
- 更多参数见 `./bin/claw serve --help`、`./bin/claw-gateway --help` 和 [网关说明](../services/gateway-rust/README.md)。

## 继续做观测实验

上面的健康巡检只需要 `robotd --socket`。采集时序轨迹时，按[只读观测实验](../integrations/microduck/README.md#只读观测实验)另起带 `--agent-socket` 的 FakeIo 实例，使用研究档中的 `bin/microduck_observe`。预热后采集 20 帧，间隔 100 ms，再[登记轨迹并核对空闲目标](../tools/embodied/README.md#按目标复验一次实验)。

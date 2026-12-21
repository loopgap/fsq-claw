# claw-gateway HTTP API 规格（实机验证矩阵底稿）

- 文档 ID：**http-api**（矩阵建议前缀 **H**）
- 采集对象：**services/gateway-rust**（hyper 1.x HTTP/1 网关）及其宿主 **src/host.rs**（**claw serve**）
- 采集基线：**git rev-parse --short HEAD** = **38ceb4c**；任务书写作 **777c4bf**，未做任何重置。dirty 状态保持用户原有：**D  integrations/microduck/embedded-builder.Dockerfile**（staged delete）、未跟踪 **deploy/**。
- 写入范围：仅本文件（新建）与其父目录 **deploy/radxa-zero3w/specs/**。未修改源码、配置、测试或 **deploy/** 下的其他文件。
- 证据优先级：源码 > 仓库既有实机报告（**deploy/radxa-zero3w/TEST-REPORT.md**、**deploy/radxa-zero3w/tests/history/TEST-MATRIX-2026-11-23-26.md**）> 接口文档（**docs/specs/claw-http-v1.openapi.json**）。冲突与缺口集中在 §9。

## 0. 阅读约定

| 记号 | 含义 |
|---|---|
| **file:line** | 相对仓库根的真实行号；行号随 HEAD 漂移，采集基线见上 |
| 板上实测 | 指 2026-11-26 全负载轮次（**TEST-REPORT.md** 第 422-437 行）与 T18/T20 证据 |
| 未在源码中找到，需实测确认 | 明确缺口，不得当作默认值使用 |
| **None** / **null** | 语义是“未知”，不是 0、不是 false（见 **crates/claw-api/src/host.rs:63**） |

## 1. 全局契约

### 1.1 传输、监听与连接上限

| 项 | 值 | 来源 |
|---|---|---|
| 协议 | HTTP/1（hyper **http1::Builder**），仅本机/受信网段使用 | **services/gateway-rust/src/unix.rs:878-885** |
| 默认监听 | **127.0.0.1:8080**；由 **FSQ_GATEWAY_LISTEN** 覆盖 | **services/gateway-rust/src/unix.rs:832,862** |
| 同时连接 | 64（信号量）；满时不排队、直接关闭新连接 | **services/gateway-rust/src/unix.rs:864,873** |
| 提交入口并发 | 32 个 **Start**/连接槽；超出立即 429 | **services/gateway-rust/src/unix.rs:45,329-349** |
| 请求头读取超时 | 2 s；超过即断开（无 HTTP 状态） | **services/gateway-rust/src/unix.rs:879** |
| 最大头缓冲 | 16 KiB | **services/gateway-rust/src/unix.rs:880** |
| 请求体/帧上限 | 262144 B（256 KiB），含宿主帧末尾换行 | **crates/claw-api/src/host.rs:11-12**；**unix.rs:461-462** |
| 响应帧上限 | 1048576 B（1 MiB） | **crates/claw-api/src/host.rs:13-14** |
| 宿主调用超时 | 所有操作均为请求到达后 30 s（Start 也只用 30 s 等待，见 1.4）；宿主侧任务预算另有 35 s 上限 | **unix.rs:39-44,375-380** |
| SSE 心跳 | 15 s 一次 **: heartbeat** 注释行 | **unix.rs:41,658** |

网关自身不解析 Content-Type；请求体一律按 UTF-8 JSON 解析。GET 与 Ack 不读请求体（**unix.rs:381** 的条件列表）。

### 1.2 认证、主体与线程

| 项 | 规则 | 来源 |
|---|---|---|
| 认证头 | **Authorization: Bearer <token>**，scheme 不区分大小写，但 token 精确常量时间比较 | **unix.rs:302-319** |
| token 来源 | **FSQ_GATEWAY_TOKEN** | **unix.rs:832** |
| principal 来源 | **FSQ_GATEWAY_PRINCIPAL**，1-64 字节 ASCII 字母数字或 **._-** | **unix.rs:821-831** |
| 宿主线程 | **headless:<principal>**，由宿主启动时创建 | **src/host.rs:326,742** |
| POST /v1/runs 的 thread_id | 必须等于宿主线程，否则 403 **forbidden** / **thread belongs to another principal** | **src/host.rs:776-780** |
| 宿主 principal 校验 | 不一致时 403 **forbidden** / **unrecognized protocol or principal** | **src/host.rs:615-621** |
| 认证顺序 | 先认证，再路由；错误 token + 不存在的路径也返回 401 而不是 404 | **unix.rs:301-322** |

### 1.3 请求体上限：两层 413

| 层 payload_limit.layer | 触发点 | encoded_bytes | 来源 |
|---|---|---|---|
| **http_body** | HTTP body 超过 262144 B，网关在连接宿主前拒绝 | null（流式读取，完整长度未知） | **unix.rs:388-397,119-137** |
| **host_frame** | body 未超限，但加上协议头/预算/newline 的宿主帧超限 | 实际帧字节数 | **unix.rs:433-463** |

413 响应体固定附加 **request_not_admitted: true** 与 **payload_limit: {layer, limit_bytes: 262144, encoded_bytes, encoding: "utf8_json"}**（**unix.rs:119-137**）。这是唯一带该字段的状态码。

推论（矩阵断言可用）：**MAX_MULTIMODAL_INPUT_BYTES** = 8 MiB（**crates/claw-api/src/types.rs:6-10**）与 **skill_invocations** 的 256 KiB 序列化上限（**crates/claw-api/src/skill.rs:210-225**）在 HTTP 入口都不可达；HTTP 实际上限恒为 262144 B。

### 1.4 超时与请求期限

| 阶段 | 期限 | 超时结果 | 来源 |
|---|---|---|---|
| 请求头 | 2 s | 直接断开连接 | **unix.rs:879** |
| 读 body | 收到请求时刻 + 30 s（Start 与非 Start 相同） | 504 **timeout** / **读取请求超时；请使用原 request_id 和原内容重试。** | **unix.rs:375-380,405-411** |
| 宿主往返（所有操作） | 30 s | 504 **timeout** / **等待已超时，后台操作可能仍在运行；…** | **unix.rs:39,44,375-380,504-524** |
| 宿主任务预算（仅 Start） | 提交时刻 + 35000 ms，写入 **HostBudget** 交给宿主执行 | 宿主侧期限不足/已到 → 504，见 4.2；网关自身仍只等 30 s | **unix.rs:42,54-71**；**src/host.rs:1436-1467** |

超时**不**证明后台未执行；重试必须复用原 **request_id** 与原内容（源码 message 明示）。

### 1.5 通用错误体与 Retry-After

所有错误体为：

~~~json
{"code":"...","message":"...","retryable":false,"recovery_required":false,"audit_reference":null}
~~~

来源：**unix.rs:112-117**；宿主错误经 **RuntimeErrorInfo** 序列化（**crates/claw-api/src/runtime.rs:592-642**），字段集与 OpenAPI Error 一致（**docs/specs/claw-http-v1.openapi.json:1035-1064**）。

**Retry-After: 1** 的唯一条件：状态 429 且错误体顶层 **retryable** 为布尔 **true**。**unix.rs:101-108**；测试见 **unix.rs:1373-1421**。

| 情况 | 是否带 Retry-After |
|---|---|
| 429 + 顶层 retryable: true（busy、rate_limit） | 带，值 1 |
| 429 + retryable: false（resource_limit、事件超限） | 不带 |
| 429 + retryable 为字符串/数字/null/缺失 | 不带（测试枚举过这些反例） |
| 503 / 504 / 502 即使 retryable: true | 不带 |

## 2. 路由覆盖表（100% unix.rs match 分支）

**unix.rs:159-186** 的 7 条精确匹配分支 + 1 条 **_ => None** 兜底：

| # | 方法 | 路径 | 操作 | 宿主 socket | 源码 |
|---|---|---|---|---|---|
| 1 | GET | /v1/runtime | Runtime | 控制 | **unix.rs:162** |
| 2 | POST | /v1/runs | Start | 普通 | **unix.rs:163** |
| 3 | POST | /v1/skills/preview | SkillPreview | 普通 | **unix.rs:164-166** |
| 4 | GET | /v1/runs/{run_id} | Snapshot | 控制 | **unix.rs:167-169** |
| 5 | GET | /v1/runs/{run_id}/events | Events | 控制 | **unix.rs:170-172** |
| 6 | GET | /v1/runs/{run_id}/diagnostics | RunDiagnostics | 控制 | **unix.rs:173-175** |
| 7 | POST | /v1/runs/{run_id}/{confirm\|cancel\|ack} | Confirm/Cancel/Ack | 控制 | **unix.rs:176-184** |
| 8 | 任意 | 其余（含错误方法、未知路径、非法 id） | None → 404 **not_found** / **unknown endpoint** | 不连接宿主 | **unix.rs:185,320-322** |

覆盖结论：8 条分支全部列出；不同 method+path 数 9（3 个动作共享 1 条分支）；HTTP 方法 2 个（GET、POST）。**没有 405**：错误方法走兜底 404。**没有 /healthz**（见 4.10）。

run_id 的路径合法性（**unix.rs:189-191**）：非空、≤96 字节、不含 ASCII 控制字符、不含百分号。不满足即 404，**不会**返回 400 **invalid run_id**（宿主的该分支经 HTTP 不可达）。

## 3. 状态码矩阵（全局）

**error_status** 把宿主/网关错误码映射到 HTTP（**unix.rs:139-157**），网关本地的 400/413/429/502/504 分支另列。

| HTTP | 触发码 | 触发条件（任一层） | retryable | Retry-After | 来源 |
|---|---|---|---|---|---|
| 200 | — | 正常；Start 成功也是 200，不是 201 | — | 无 | **unix.rs:467-479**；**facade.rs:53-65** |
| 400 | invalid_request | JSON 解析失败、字段缺失/类型错（Confirm/Cancel/Preview 的未知字段也被拒）、Start body 非对象、Confirm 指纹为空、Cancel.reason 空或 >512 B、request_id >96 B、宿主帧 version 不支持或字段非法（例外见 503）、body 读取中途失败 | false | 无 | **unix.rs:381-427,193-208**；**src/host.rs:785-792,858-871** |
| 401 | unauthorized | 缺少/错误/空 Bearer token；Bearer 后双空格也算错 | false | 无 | **unix.rs:302-319** |
| 403 | forbidden | 宿主 principal 与网关不一致；Start.thread_id 不是宿主线程 | false | 无 | **src/host.rs:615-621,776-780** |
| 403 | permission_denied | 策略/工具/技能可见性拒绝（preview 的 step 被 profile 排除） | false | 无 | **runtime.rs:613**；**skill_run.rs:209-263** |
| 404 | not_found | 未知路径/错误方法/非法 id；run 不存在；run 不属于本线程；agent 不存在 | false | 无 | **unix.rs:320-322**；**src/host.rs:886-899**；**facade.rs:160-196** |
| 409 | conflict | Confirm 与当前待确认动作不匹配（状态/序号/指纹任一不符） | false | 无 | **src/host.rs:840-857** |
| 409 | idempotency_conflict | 同 (thread_id, request_id) 但内容不同 | false | 无 | **facade.rs:2894-2906**；**error.rs:122-126** |
| 409 | confirmation_required | 运行处于待确认（作为同步错误出现时） | false | 无 | **runtime.rs:614** |
| 409 | recovery_required | 运行需要恢复决策；audit_reference 携带 action_id | false | 无 | **runtime.rs:615,636-639** |
| 409 | governance_stale | 治理审批过期 | false | 无 | **runtime.rs:628** |
| 413 | invalid_request | body 或宿主帧 >262144 B；带 request_not_admitted/payload_limit | false | 无 | **unix.rs:119-137,390-400,433-463** |
| 429 | busy | 32 个提交槽满（网关本地，Connection: close）；运行准入满（runtime_tasks: active/limit）；存储账本/保留作用域（storage_accounting、runtime_outstanding）或订阅超额（too many subscriptions） | true | 1 | **unix.rs:329-349**；**runtime.rs:610** |
| 429 | rate_limit | 供应商/调用限流 | true | 1 | **runtime.rs:603** |
| 429 | resource_limit | 宿主侧资源上限拒绝（事件/存储/计划序列化超限） | **false** | **无** | **runtime.rs:609**；**unix.rs:550-601**；**skill_run.rs:262** |
| 502 | 兜底（provider/tool/config/agent/execution/internal 等） | 宿主返回的 code 不在上表；宿主不可达；帧既非 Result 也非 Error；not_accepting；controller 快照失效；SSE 缺初始快照 | 各自字段 | 无 | **unix.rs:139-157,499-520**；**facade.rs:160-196** |
| 503 | unavailable | 诊断模式/离线/在线未验证；启动读不到 boot clock 或期限；**Start 宿主帧不兼容**（仅当宿主 code=invalid_request 且 message 恰为 **invalid request frame**）；无法读取事件字节限制 | false | 无 | **unix.rs:353-374,485-494,584-600**；**src/host.rs:786-803** |
| 503 | resource_limit | 初始事件快照超过事件字节上限或传输不完整；初始快照编码失败 | false | 无 | **unix.rs:565-575,595-601** |
| 504 | timeout | 读 body 超时；宿主往返超时；宿主预算期限不足/已到 | true（facade timeout）/**false（网关本地超时）** | 无 | **unix.rs:404-410,506-520**；**src/host.rs:1436-1467** |

**不会出现**：201、204、405、500。矩阵不要断言这些状态。

## 4. 端点规格与实机验证

公共变量（每个端点命令都可直接复用；token 需与 gateway 进程一致）：

~~~bash
export BASE=http://127.0.0.1:8080
test -n "$TOKEN" || { echo '先 export TOKEN=<gateway 进程的 FSQ_GATEWAY_TOKEN>'; exit 1; }
AUTH="Authorization: Bearer $TOKEN"
RT=$(curl -sS -H "$AUTH" "$BASE/v1/runtime")
export THREAD=$(printf '%s' "$RT" | python3 -c 'import json,sys;print(json.load(sys.stdin)["thread_id"])')
export FP=$(printf '%s' "$RT" | python3 -c 'import json,sys;print(json.load(sys.stdin)["snapshot_fingerprint"])')
printf 'THREAD=%s FP=%s' "$THREAD" "$FP"; echo
~~~

### 4.1 GET /v1/runtime

请求参数：

| 参数 | 位置 | 必填 | 语义 | 来源 |
|---|---|---|---|---|
| storage=1 | query | 否 | **精确等于 1** 才附带 storage_status；storage=true 或 storage=2 被忽略 | **unix.rs:323-327,428-429** |

响应顶层（**src/host.rs:119-136,722-774**）：

| 字段 | 类型 | 语义 | 来源 |
|---|---|---|---|
| snapshot_fingerprint | sha256:... | 当前不可变运行快照指纹；Start/Confirm 的基线 | **controller.rs:627-657** |
| thread_id | string | headless:<principal> | **src/host.rs:742** |
| microduck | object? | 已绑定 microduck 时的 manifest（RPC/超时/帧限制/参数） | **src/host.rs:743** |
| resource_limits | object? | 配置限制（嵌套 run/storage/os_memory） | **src/host.rs:744**；**budget.rs:189-225** |
| resource_status | object | 组隔离/内存/swap/pids 观测；None=未知 | **src/host.rs:745-747**；**crates/claw-api/src/host.rs:63-76** |
| resource_usage | object | {active,waiting,available_active,available_waiting} | **src/host.rs:748-752**；**budget.rs:20-25** |
| resource_usage_mode | diagnostic/ordinary | 上面 resource_usage 取自诊断槽还是普通槽 | **src/host.rs:753-757** |
| admission | object | {ordinary,diagnostic,stop} 三套准入快照 | **src/host.rs:758**；**facade.rs:1140-1144** |
| model_context | object | {context_window,output_reserve,headroom,system_tokens,tool_schema_tokens,input_budget_tokens} | **src/host.rs:759**；**agent/process.rs:62-76** |
| maintenance | object | 维护/保留策略状态 | **src/host.rs:760** |
| configuration | object | 非密配置：runtime.max_terminal_requests/terminal_retention_days、memory.max_entries、agent.max_concurrent_runs/context_window/max_tokens | **src/host.rs:761-772** |
| storage_status | object? | 仅 storage=1；字段为 10 个字节计数（memory/graph/media/WAL/backup/logs/unknown/reserved）+ reservations + 可选 reservation_records；旧宿主为 null；读取失败返回错误（message 前缀 **无法读取存储状态：**）而非 null | **unix.rs:472-479,428-429**；**src/host.rs:723-737**；**crates/claw-runtime/src/storage_budget.rs:130-145** |

状态：200 / 401 / 429（存储读取槽或资源上限）/ 502（宿主不可达或未映射错误）/ 504。无 404（路径固定）。

~~~bash
curl -sS -o /tmp/h-runtime.json -w 'HTTP %{http_code}' -H "$AUTH" "$BASE/v1/runtime"; echo
python3 - <<'PY'
import json
d=json.load(open('/tmp/h-runtime.json'))
assert d['thread_id'].startswith('headless:'), d['thread_id']
assert d['snapshot_fingerprint'].startswith('sha256:'), d['snapshot_fingerprint']
assert isinstance(d['resource_status']['online_allowed'], bool)
assert d['resource_status']['profile'] in ('diagnostic','full','restricted')
assert d['resource_usage_mode'] in ('diagnostic','ordinary')
print('H01 PASS', d['resource_usage_mode'], d['resource_status']['profile'], d['resource_status']['online_allowed'])
PY
~~~

实机验证方法（H01）：上面的 200 断言；再执行 GET /v1/runtime?storage=1，断言 storage_status 为对象（含 10 个字节计数字段与 reservations）或 null（旧宿主）。

### 4.2 POST /v1/runs

请求字段（**crates/claw-api/src/runtime.rs:81-183**）：

| 字段 | 必填 | 语义/约束 | 违反时 | 来源 |
|---|---|---|---|---|
| thread_id | 是 | 必须等于 /v1/runtime.thread_id | 403 forbidden（宿主比较在 facade 校验之前） | **src/host.rs:776-780** |
| request_id | 是 | 客户端幂等键；≤96 UTF-8 字节；与内容共同构成 durable identity | 缺失→400；>96→400；空串→502（CommandRequest::validate 的 Config） | **src/host.rs:781-783**；**runtime.rs:102-112** |
| user_message | 见说明 | 可为空，仅当有 skill_invocations 或含图片/文件的 input_parts | 空且无替代→502 Config | **runtime.rs:112-140** |
| snapshot_fingerprint | 是 | 必须匹配控制器仍保留的快照 | 空→502 Config；不匹配→502 controller / runtime snapshot '<fp>' is no longer available | **facade.rs:2943**；**controller.rs:480-499** |
| agent_id | 否 | 覆盖线程默认 agent；空串非法 | 空→502 Config；不存在→404 | **runtime.rs:88-90,142-150**；**facade.rs:2521-2536** |
| input_parts | 否 | 多模态部件，最多 8 个、合计 ≤8 MiB；支持 Text/FileText/ImageUrl/ImageBase64；客户端媒体引用（ImageRef）被拒 | 超限或 part 校验失败→502 config；ImageRef→**403 permission_denied**；HTTP 入口先被 262144 B 限制 | **types.rs:6-10**；**runtime.rs:150-174** |
| skill_invocations | 否 | 显式固定技能，1-12 个；skill 非空、arguments 必须对象；deny_unknown_fields；序列化 ≤256 KiB | 空数组/超限/未知字段→400（网关先解析）或 502（validate）；未知技能→502 tool | **claw-api/src/skill.rs:56-61,210-225**；**runtime.rs:174-182** |

响应 RunAccepted（**facade.rs:53-65**）：

| 字段 | 语义 |
|---|---|
| thread_id/request_id/run_id/trace_id/agent_id | 持久身份；run_id 形如 agent:<trace_id> |
| snapshot_fingerprint | 实际使用的快照指纹 |
| replay | true=同一身份同一内容的重放，未再次执行 |
| dedupe_expires_at | 可选；固定重试窗口到期时间（旧记录缺省） |

关键语义：

- (namespace, thread_id, request_id) 是唯一键；同键同内容 → 200 replay:true；不同内容 → 409 idempotency_conflict（**facade.rs:2888-2917**；**docs/CLAW_RUNTIME_ARCHITECTURE.md:73-77**）。内容比较只覆盖 **user_message、input_parts、skill_invocations、tool_call**（**crates/claw-runtime/src/session.rs:382-404**）；**snapshot_fingerprint 与 agent_id 不参与比较**——只改这两个字段仍会重放原记录，因此不能用来制造 409。
- 重放**仍先占用准入槽**：槽满时同一请求也返回 429，而不会免费拿到 200（**facade.rs:2811-2814** 在重放判断之前）。
- 诊断模式/离线：**microduck health**（常量 **src/host/provider.rs:18**，比较前 trim）或显式技能可提交；否则 503 unavailable / **离线模式接受 microduck health 或显式技能；在线模型须先验证服务组限制**（**src/host.rs:786-803**）。该中文措辞在旧板上为“诊断模式仅接受…”，矩阵断言 code 而非整句（见 §9 风险）。
- 非诊断模式还要求 resource_status.online_allowed == true，否则 503 且 message 为对应检查项消息（**src/host.rs:794-803**）。
- 预算：**只有 Start 携带 HostBudget（协议 v2）**，其余操作发送 v1 帧；网关读不到 boot clock 或算不出期限 → 503 unavailable；宿主读不到 boot clock → 503；期限非法/时钟不匹配 → 400；剩余期限不足或已到 → 504 timeout（**unix.rs:353-380,433-450**；**src/host.rs:1419-1467**）。
- 准入：max_concurrent_runs 与 runtime.resources.active_tasks 取小（**services.rs:877-886**）；普通/诊断/stop 三套槽；诊断槽固定 (1,0) 非排队（**facade.rs:2728-2734,1521-1527**）。满时 429 busy / **runtime is busy (runtime_tasks: active/limit)**，retryable:true，带 Retry-After: 1。
- 32 个提交槽由网关单独限制：满时 429 busy / **提交入口已满；请查询原 run_id，或稍后使用原 request_id 和原内容重试。**，并带 Connection: close（**unix.rs:329-349**）。槽从 auth 之后一直持有到响应完成（含读 body 与等待宿主），所以**慢 body 能稳定占槽**，而不读响应不能。
- **Start 的顶层未知字段被忽略**：CommandRequest 没有 deny_unknown_fields（**crates/claw-api/src/runtime.rs:82-98**），多传字段不会 400；而 Confirm/Cancel/Preview 是 deny_unknown_fields（**crates/claw-api/src/host.rs:145-166**），未知字段→400。

状态：200 / 400 / 401 / 403 / 404 / 409 / 413 / 429 / 502 / 503 / 504。

~~~bash
REQ=$(python3 -c 'import uuid;print(uuid.uuid4())')
curl -sS -o /tmp/h-start.json -w 'HTTP %{http_code}' -X POST "$BASE/v1/runs" \
  -H "$AUTH" -H 'Content-Type: application/json' \
  -d '{"thread_id":"'"$THREAD"'","request_id":"'"$REQ"'","user_message":"microduck health","snapshot_fingerprint":"'"$FP"'"}'
echo
python3 - <<'PY'
import json
d=json.load(open('/tmp/h-start.json'))
assert d['replay'] is False, d
assert d['run_id'] and d['trace_id'] and d['agent_id']
print('H04 PASS', d['run_id'])
PY
~~~

实机验证方法（H04）：上面的 microduck health 提交；期望 200、replay:false、返回 run_id。随后用 4.3 轮询到终态，再用 4.7 ack。

### 4.3 GET /v1/runs/{run_id}

请求：仅路径参数；run_id 合法性见 §2。无 query。

响应 RunSnapshot（**crates/claw-api/src/runtime.rs:673-694**）：

| 字段 | 语义/断言点 |
|---|---|
| thread_id/request_id/run_id/trace_id/agent_id | 持久身份；run_id 必须与路径一致 |
| snapshot_fingerprint | 该 run 绑定的快照；Confirm 必须回传它 |
| state | 9 态之一：accepted/running/waiting_confirmation/recovery_required/cancelling/cancelled/completed_pending_ack/completed/failed（**runtime.rs:185-198**） |
| sequence | 单调事件序号；Confirm 必须回传**当前快照的**该值 |
| messages | **本次 run 自己的消息**，不是线程历史长度；health run 实测为 0 或 1 |
| pending_action | 待确认/待恢复动作摘要（ActionSummary）；Confirm 的前置条件 |
| error | 失败时的 {code,message,retryable,recovery_required,audit_reference} |
| recovery_required | 是否需要操作者恢复决策 |
| ack_required | 是否必须 ack 才释放保留与准入 |
| ecc | ECC 周期/证据状态（可选字段组） |
| started_at/updated_at | RFC3339；旧记录可能缺省 |

状态：200 / 401 / 404（不存在或不属于本线程）/ 502 / 504。非法 run_id → 404 而非 400。

~~~bash
RID=$(python3 -c 'import json;print(json.load(open("/tmp/h-start.json"))["run_id"])')
for i in $(seq 1 40); do
  curl -sS -H "$AUTH" "$BASE/v1/runs/$RID" -o /tmp/h-snap.json
  ST=$(python3 -c 'import json;print(json.load(open("/tmp/h-snap.json"))["state"])')
  case "$ST" in completed|completed_pending_ack|failed|cancelled) break;; esac
  sleep 0.5
done
python3 - <<'PY'
import json
d=json.load(open('/tmp/h-snap.json'))
assert d['state'] in ('completed_pending_ack','completed','failed','cancelled'), d['state']
assert d['run_id']
print('H18 PASS', d['state'], 'ack_required=', d['ack_required'], 'messages=', len(d['messages']))
PY
~~~

实机验证方法（H18）：轮询到终态；期望终态属于上述 4 个，ack_required 为布尔，messages 为数组。

### 4.4 GET /v1/runs/{run_id}/events

请求：仅路径参数；无 body、无 query。响应是 text/event-stream。

SSE 语法（**unix.rs:528-706**）：

| 帧 | 内容 |
|---|---|
| 首帧 | event: snapshot + id: <sequence> + data: <RunSnapshot JSON> |
| 后续帧 | event: event + id: <sequence> + data: <RuntimeEvent JSON> |
| 心跳 | 每 15 s **: heartbeat** 注释行 |
| 缺口补偿 | 检测到序号缺口时重新读取快照并以 event: snapshot 补发 |

字节限制：event_limit = min(resource_limits.max_item_bytes, resource_limits.event_page_bytes, 1048576)；队列容量 (event_page_bytes / event_limit).clamp(1,8)（**unix.rs:550-554**）。默认配置下为 min(256 KiB, 512 KiB, 1 MiB) = 256 KiB（**budget.rs:203-225**）。超限的三种表现必须区分：
- **初始快照超限/传输不完整**（首帧读取 InvalidData 或 encoding 失败）→ **503 resource_limit**，message 为 **事件快照超过字节上限或传输不完整；…** 或 **当前快照超过事件字节限制；…**，无 Retry-After（**unix.rs:565-575,595-601**）。
- **宿主返回错误帧** → 经 error_status 映射，可能是 429 resource_limit（retryable:false、无 Retry-After）或 502/503（**unix.rs:584-586**）。
- **流已开始后** 出现超限、编码失败、读错误或缺口且补发失败 → 直接终止流（连接关闭），不会再有 HTTP 状态码（**unix.rs:647-705,722-726**）。

RuntimeEvent（**runtime.rs:645-757**）：{thread_id,request_id,trace_id,run_id?,agent_id?,sequence,snapshot_fingerprint,state,kind}；kind.type 为 snapshot/accepted/token/tool_started/tool_completed/confirmation_required/recovery_required/completed/cancelled/failed/ack_required/ecc_updated。

状态：200（开始流之前的所有错误走普通 JSON）；401；404；429/503 resource_limit；502（连接控制 socket 失败/缺初始快照 invalid_response/未映射错误）；503 unavailable（无法读取事件字节限制）；504。200 之后不会再有错误状态。

~~~bash
timeout 8 curl -sS -N -H "$AUTH" "$BASE/v1/runs/$RID/events" -o /tmp/h-events.txt || true
head -n 3 /tmp/h-events.txt
grep -q '^event: snapshot' /tmp/h-events.txt && echo 'H19 PASS'
~~~

实机验证方法（H19）：一个已终态 run 的流也应先给 snapshot；断言首行 event: snapshot、存在 id:、随后可收到 event: event 或直接结束。不要用小于 15 s 的超时去断言心跳。

### 4.5 POST /v1/runs/{run_id}/confirm

请求字段（**crates/claw-api/src/host.rs:152-159**，deny_unknown_fields）：

| 字段 | 必填 | 语义 | 违反时 | 来源 |
|---|---|---|---|---|
| approved | 是 | true 批准并续跑原 run；false 拒绝，走取消路径（reason=confirmation rejected） | 缺失/非布尔→400 | **unix.rs:193-208** |
| snapshot_fingerprint | 是 | 必须等于当前快照指纹；空串→400 | 不匹配→409 conflict | **src/host.rs:840-857** |
| sequence | 是 | 必须等于当前快照的 sequence（u64） | 不匹配→409 conflict | 同上 |

前置条件：run 必须处于 waiting_confirmation 且有 pending_action；否则 409 conflict / **confirmation does not match the current pending action**（**src/host.rs:840-857**）。通过宿主检查后 facade 仍可能返回 502 config / **run '<id>' is not waiting for confirmation**（**facade.rs:3298-3340**，竞态窗口）；phase 非 Running → 502 not_accepting（**facade.rs:3306-3309**）。

响应：200 RunAccepted（run_id 与原 run 相同）。approved=true 时 replay:false；approved=false 时返回 replay:true（**facade.rs:3372-3381**），因为拒绝实际转成取消。

状态：200 / 400 / 401 / 404 / 409 / 429（续跑准入满）/ 502 / 504。

~~~bash
curl -sS -o /tmp/h-confirm.json -w 'HTTP %{http_code}' -X POST "$BASE/v1/runs/$RID/confirm" \
  -H "$AUTH" -H 'Content-Type: application/json' \
  -d '{"approved":true,"snapshot_fingerprint":"'"$FP"'","sequence":0}'
echo
python3 -c 'import json;d=json.load(open("/tmp/h-confirm.json"));print(d.get("code"),"|",d.get("message"))'
~~~

实机验证方法（H20）：对一个已 completed 的 run 发送上面的请求；期望 **409**、code=conflict、message 为 **confirmation does not match the current pending action**。这证明状态/指纹/序号三重校验生效，且不需要构造真实确认。
H21（成功路径）：轮询 GET /v1/runs/{id} 到 state=waiting_confirmation，用该快照的 sequence 与 snapshot_fingerprint 重发；期望 200 RunAccepted。**该状态无法从 HTTP 直接构造**，需由 require_confirmation 工具触发；诊断 profile 下不产生（见 §9）。

### 4.6 POST /v1/runs/{run_id}/cancel

请求字段（**crates/claw-api/src/host.rs:161-166**，deny_unknown_fields）：

| 字段 | 必填 | 语义 | 违反时 | 来源 |
|---|---|---|---|---|
| reason | 是 | 非空白，1-512 UTF-8 字节 | 空/空白/>512→400 invalid_request / **cancel reason must have 1 to 512 bytes** | **src/host.rs:858-871** |

响应：200，body 为 JSON null（Empty，**docs/specs/claw-http-v1.openapi.json:1065-1067**）。

语义：重复取消幂等——**已 cancelled** 与正在取消都等待投影收敛后返回 200（**facade.rs:3494-3497,3529-3533**）；对 **failed/completed/completed_pending_ack** 取消 → 502 config / **run '<id>' is already terminal**（completed_pending_ack 算终态，**runtime.rs:218-225**；**facade.rs:3456-3466,3498-3500**）；recovery_required → 409 且 audit_reference=action_id；若恢复动作身份缺失则 502 execution / **run requires recovery but its action identity is unavailable**（**facade.rs:3509-3521**）。注意 **cancelled 也是终态却返回 200**——判读不能只看状态是否终态。

状态：200 / 400 / 401 / 404 / 409 / 429 / 502 / 504。

~~~bash
curl -sS -o /tmp/h-cancel.json -w 'HTTP %{http_code}' -X POST "$BASE/v1/runs/$RID/cancel" \
  -H "$AUTH" -H 'Content-Type: application/json' \
  -d '{"reason":"matrix cancel probe"}'
echo
python3 -c 'import json;d=json.load(open("/tmp/h-cancel.json"));print(d if d is None else (d.get("code"),d.get("message")))'
~~~

实机验证方法（H22）：对已终态 run 执行；期望 502、code=config、message 含 **already terminal**。
H23（200 路径）：Start 后立即取消一个仍 running 的 run；期望 200 + null。health run 很快，存在竞态；若得到 502 already terminal 记为“未命中窗口”，不得记 FAIL。

### 4.7 POST /v1/runs/{run_id}/ack

请求：**不解析 body**（**unix.rs:381** 只对 Start/Confirm/Cancel/SkillPreview 读 body）；建议发空 body 或 {}，不要依赖其内容。

响应：200，JSON null。

语义（全部按源码顺序，**facade.rs:4501-4617**）：

- ack_required 在 Completed 事件持久化时置 true（**facade.rs:7289-7293**）；completed_pending_ack 是终态但**继续占用准入槽**，ack 后才释放（板上 T20：不 ack 20×200+10×429，逐次 ack 30×200，**TEST-MATRIX-2026-11-23-26.md:75**）。
- 前置：生命周期 phase 必须是 Running 或 Quiescing，否则 502 **not_accepting**（retryable:true）。
- 先等待事件 worker/agent worker flush；flush 超时 → 502 execution / **runtime event flush timed out before acknowledgement**。
- 状态必须是 completed_pending_ack 或 completed，否则 502 config / **run '<id>' is not awaiting acknowledgment**（**先判状态**，所以 recovery_required run ack 得到的是 config 而不是 execution）；状态通过后，若 pending_action 或 recovery_required 仍在 → 502 execution / **request still requires recovery; acknowledgment is unavailable**；若原任务仍有已保留预算工作 → 502 execution / **original task still has retained work; acknowledgment is unavailable**。
- 成功路径：请求账本写为 completed、ack_required=false，清理完成回执（acknowledge_completed），删除 run 的事件明细（delete_runtime_event_details），再跑一次终端保留清理。重复 ack 落回 completed 的幂等路径并返回 200。
- ack 走单槽操作者门；门忙时返回 429 busy（**facade.rs:4630-4650** 的重试注释）。

状态：200 / 401 / 404 / 429（保留操作者/存储槽忙）/ 502 / 504。

~~~bash
curl -sS -o /tmp/h-ack.json -w 'HTTP %{http_code}' -X POST "$BASE/v1/runs/$RID/ack" -H "$AUTH" -d '{}'
echo; cat /tmp/h-ack.json; echo
curl -sS -H "$AUTH" "$BASE/v1/runs/$RID" | python3 -c 'import json,sys;d=json.load(sys.stdin);print(d["state"], d["ack_required"]); assert d["state"]=="completed" and d["ack_required"] is False'
~~~

实机验证方法（H24）：对 completed_pending_ack run ack；期望 200 null，随后快照 state=completed、ack_required=false。再 ack 一次仍 200。对 failed run ack，期望 502 config。

### 4.8 GET /v1/runs/{run_id}/diagnostics

请求：仅路径参数；**无 cursor 参数**（网关始终传 None，**src/host.rs:814-822**）。响应 RunDiagnostics（**crates/claw-runtime/src/projection.rs:49-65**）：

| 字段 | 语义 |
|---|---|
| run_id/snapshot_fingerprint | 持久身份 |
| budget/persisted_budget | 活跃预算与持久预算检查点；未知为 null |
| agent_context_budget | 上下文预算快照 |
| storage_tail | 持久写入尾部阶段 |
| graph_writes | 图写入诊断页：writes ≤16 条、每条 stages ≤9（超出 stages_truncated=true），页级 truncated；observed_at 为采样时刻 |
| cancelled | 取消状态 |
| worker_settled | 可选；工作线程是否已结算 |
| actions | 动作级诊断数组（RunActionDiagnostic）；单页 ≤33 行且受 max_item_bytes 字节上限约束（**checkpoint.rs:2134**） |
| next_graph_cursor | 页游标；动作多到分页时**可能非 null**，但 HTTP 没有 cursor 入参，无法续页（**facade.rs:5109,5164**；**services.rs:1012-1020**） |

状态：200 / 401 / 404 / 429 / 502 / 504。

~~~bash
curl -sS -o /tmp/h-diag.json -w 'HTTP %{http_code}' -H "$AUTH" "$BASE/v1/runs/$RID/diagnostics"; echo
python3 - <<'PY'
import json
d=json.load(open('/tmp/h-diag.json'))
assert d['run_id']
assert isinstance(d['actions'], list)
print('H25 PASS', d['run_id'], 'actions=',len(d['actions']), 'worker_settled=',d.get('worker_settled'))
PY
~~~

实机验证方法（H25）：对同一 RID 请求；期望 200 且 run_id 一致。对不存在 id 请求，期望 404（H26）。

### 4.9 POST /v1/skills/preview

请求字段（**crates/claw-api/src/host.rs:145-150**，deny_unknown_fields；**skill.rs:56-61,210-225**）：

| 字段 | 必填 | 语义 | 违反时 |
|---|---|---|---|
| agent_id | 是 | 非空；不存在→404 not_found | 空→400（网关 valid_body） |
| invocations | 是 | 1-12 个 {skill, arguments}；skill 非空、arguments 必须对象；未知字段拒绝 | 空数组/结构错→400 |

响应 SkillPlanPreview（**skill_run.rs:186-207**）：

| 字段 | 语义 |
|---|---|
| snapshot_fingerprint | 依据的当前快照 |
| plan_fingerprint | 冻结计划指纹 |
| invocations[] | {skill, template_fingerprint, predicate, require_confirmation, steps[]}；steps[] 为 {action, arguments, unresolved_arguments}；前序步骤结果保持未绑定 |

不执行业务、不调用 provider/设备（**docs/CLAW_RUNTIME_ARCHITECTURE.md:63**）。未知技能或仅 guidance 技能 → 502 tool / **unknown skill '<id>'** 或 **skill '<id>' is guidance only**（**skill_run.rs:129-139**）；计划序列化 >256 KiB → 429 resource_limit（**skill_run.rs:262**）；agent 工具 profile 排除某 step → 403 permission_denied。

状态：200 / 400 / 401 / 403 / 404 / 429 / 502 / 504。**源码未见 503 分支**（OpenAPI 声明了 503，见 §9）。

~~~bash
curl -sS -o /tmp/h-preview.json -w 'HTTP %{http_code}' -X POST "$BASE/v1/skills/preview" \
  -H "$AUTH" -H 'Content-Type: application/json' \
  -d '{"agent_id":"default-agent","invocations":[{"skill":"microduck-health","arguments":{}}]}'
echo
python3 - <<'PY'
import json
d=json.load(open('/tmp/h-preview.json'))
assert d['snapshot_fingerprint'].startswith('sha256:')
assert d['plan_fingerprint']
assert d['invocations'][0]['skill']=='microduck-health'
assert d['invocations'][0]['steps'][0]['action']=='microduck_health'
print('H27 PASS', d['plan_fingerprint'][:16])
PY
~~~

实机验证方法（H27）：上面的 microduck-health 预览；期望 200 且 step action 为 microduck_health。若该 agent 的 profile 排除只读工具，得到 403 时记“profile 前置不满足”，不是 FAIL。
H28：invocations: []；期望 400 invalid_request。
H29：skill 为 no-such-skill；期望 502 tool。

### 4.10 /healthz（不存在）

| 项 | 结论 | 证据 |
|---|---|---|
| 路由 | **未在源码中找到** | **unix.rs:159-186** 无此分支；git grep -i healthz 在全仓库无命中 |
| 实际响应 | 404 not_found / unknown endpoint | **unix.rs:320-322** |
| 存活探针替代 | GET /v1/runtime（200 且 snapshot_fingerprint 有效） | **src/host.rs:722-774** |
| OpenAPI | 也未声明该路径 | **docs/specs/claw-http-v1.openapi.json:13-271** |

~~~bash
curl -sS -o /tmp/h-healthz.json -w 'HTTP %{http_code}' -H "$AUTH" "$BASE/healthz"; echo
python3 -c 'import json;d=json.load(open("/tmp/h-healthz.json"));print(d["code"],"|",d["message"])'
~~~

实机验证方法（H36）：期望 404、code=not_found、message=unknown endpoint。若未来返回 200，说明部署的 gateway 版本超出本基线，需重新采集路由。

## 5. 错误码 → HTTP → 中文判读 → 板端复现

code 由 RuntimeErrorInfo::from_error 决定（**crates/claw-api/src/runtime.rs:592-642**），HTTP 由 error_status 决定（**unix.rs:139-157**）。共 31 个 ClawError 映射码 + 8 个网关/宿主本地码（invalid_request、unauthorized、forbidden、conflict、unavailable、not_accepting、controller、invalid_response）。

| code | HTTP | retryable | 中文判读 | 典型触发 / 板端复现 |
|---|---|---|---|---|
| invalid_request | 400/413 | false | 请求格式或字段非法，未提交执行 | 发坏 JSON、缺字段、空 cancel reason、413 |
| unauthorized | 401 | false | token 缺失或不匹配 | 用错 token 请求任意端点 |
| forbidden | 403 | false | 调用主体/线程与宿主不匹配 | Start.thread_id 写成别的值 |
| permission_denied | 403 | false | 策略拒绝（工具/技能 step 不可见、客户端媒体引用） | preview 一个 profile 排除的技能；Start 里传 ImageRef |
| not_found | 404 | false | run/agent/路径不存在 | GET /v1/runs/no-such；未知路径 |
| conflict | 409 | false | 确认载荷与当前待确认动作不匹配 | 对已完成 run 发 confirm |
| idempotency_conflict | 409 | false | 同一 request_id 携带了不同内容（比较 user_message/input_parts/skill_invocations/tool_call） | 同 id 改 user_message 再提交 |
| confirmation_required | 409 | false | 运行正在等待人工确认 | 同步入口遇到待确认动作 |
| recovery_required | 409 | false | 需要恢复决策；audit_reference=action_id | 取消/恢复处于 recovery 的 run |
| governance_stale | 409 | false | 治理审批已过期 | 需治理审批的场景 |
| busy | 429 | **true** | 容量/准入饱和（不是业务失败） | 占满准入槽后继续提交；填满 32 个提交槽 |
| rate_limit | 429 | **true** | 被供应商/调用限流，应退避 | 上游限流时的异常路径 |
| resource_limit | 429/503 | **false** | 资源上限拒绝；缩小输入或清理存储，盲目重试无益 | 初始快照 >256 KiB 得 503；宿主侧事件/存储上限得 429；预览计划超限得 429 |
| unavailable | 503 | false | 当前不可执行或未就绪：诊断模式、离线、在线组限制未验证、宿主协议不匹配、事件字节限制不可读 | 诊断 profile 下提交 hello |
| timeout | 504 | true | 超时；后台可能仍在运行，查原 run_id | 不发 body 等 30 s；宿主被暂停 |
| provider | 502 | false/true | 模型调用失败 | 上游错误 |
| tool | 502 | false | 工具失败（含未知技能） | preview no-such-skill |
| memory/channel | 502 | true | 存储/通道瞬时失败 | 依赖外部服务 |
| config | 502 | false | 配置或状态约束不满足 | ack 一个 running run；取消终态 run |
| auth | 502 | false | 凭据失败 | 上游鉴权 |
| internal | 502 | false | 内部错误 | 不应常态出现 |
| agent | 502 | false | Agent 层失败；板上实测为上下文预算耗尽 | microduck health 在旧板上的 state=failed（不是 HTTP 502，见 §6） |
| context / context_recovery_required | 502 | false | 上下文不可继续，需恢复 | 长对话/恢复场景 |
| scheduler | 502 | true | 调度瞬时失败 | 并发/维护 |
| run_budget_exceeded | 502 | false | 单次 run 预算耗尽 | 长任务 |
| execution | 502 | false | 执行期约束失败（flush 超时、状态已达标但恢复未清、保留预算工作） | ack 时事件 flush 超时；取消时恢复动作身份缺失 |
| serialization/database/io | 502 | true | 编解码/存储 IO 瞬时失败 | 磁盘/账本异常 |
| credential / credential_not_found | 502 | false | 凭据无效/缺失 | 未配置密钥 |
| governance_approval_required / governance_rejected | 502 | false | 治理审批缺失/被拒 | 治理边界 |
| other | 502 | false | 未分类错误 | 兜底 |
| not_accepting（facade 本地） | 502 | **true** | 宿主正在 Quiescing/Draining/Flushing/Closed，不接纳新请求；**无 Retry-After**（非 429） | 宿主停机/排空窗口 |
| controller（facade 本地） | 502 | false | 快照指纹已失效（配置切换/历史淘汰） | Start 回传旧 snapshot_fingerprint |
| invalid_response（网关本地） | 502 | false | 宿主返回了既非 Result 也非 Error 的帧 | 版本不匹配/协议损坏 |

### 5.1 按状态码的板端最小复现

| 目标 | 最小操作 | 断言 | 对应矩阵 ID |
|---|---|---|---|
| 200 | GET /v1/runtime | 200，snapshot_fingerprint 以 sha256: 开头 | H01 |
| 400 | 发一个坏 JSON（缺右括号） | 400 invalid_request / invalid request body | H09 |
| 401 | Authorization: Bearer wrong | 401 unauthorized / invalid bearer token | H12 |
| 403 | Start.thread_id 写成 anything-else | 403 forbidden / thread belongs to another principal | H07 |
| 404 | GET /v1/runs/no-such-run 或 GET /healthz | 404 not_found / unknown endpoint 或 run was not found | H13/H26/H36 |
| 409 | 对已 completed run 发 confirm（sequence:0） | 409 conflict / confirmation does not match the current pending action | H20 |
| 409 | 同 (thread,request_id) 改内容再 POST | 409 idempotency_conflict | H06 |
| 413 | 用 Python 发约 270 KB body | 413，payload_limit.layer=http_body，encoded_bytes=null | H10 |
| 413 | body 约 262100 B，使宿主帧超限 | 413，layer=host_frame，encoded_bytes 为整数 | H11 |
| 429 | 先提交 1 个 run 不 ack（板为单槽）再提交 | 429 busy / runtime is busy (runtime_tasks: 1/1)，带 Retry-After: 1 | H17 |
| 429 | 32 个连接只发请求头/部分 body，占满提交槽后再发第 33 个（单纯不读响应无效，槽随 handler 结束释放） | 429 busy / 提交入口已满…，Connection: close | H33 |
| 502 | 对已 completed run 发 cancel | 502 config / run '<id>' is already terminal | H22 |
| 502 | preview no-such-skill | 502 tool / unknown skill 'no-such-skill' | H29 |
| 502 | 停宿主后 GET /v1/runtime（破坏性，需恢复） | 502 unavailable / 宿主连接不可用… | H31 |
| 503 | 诊断 profile 下 Start.user_message 为 hello | 503 unavailable；断言 code，message 随构建 | H16 |
| 504 | 发头 + Content-Length: 10 但不发 body，等 32 s | 504 timeout / 读取请求超时… | H30 |

413 body 生成（H10）：

~~~bash
python3 - <<'PY' >/tmp/h-413.json
import json
print(json.dumps({"thread_id":"x","request_id":"y","user_message":"a"*270000,"snapshot_fingerprint":"f"}))
PY
curl -sS -o /tmp/h-413-resp.json -w 'HTTP %{http_code}' -X POST "$BASE/v1/runs" \
  -H "$AUTH" -H 'Content-Type: application/json' --data-binary @/tmp/h-413.json; echo
python3 -c 'import json;d=json.load(open("/tmp/h-413-resp.json"));assert d["payload_limit"]["layer"]=="http_body";assert d["payload_limit"]["limit_bytes"]==262144;print("H10 PASS")'
~~~

504 读超时（H30，只读探测，不改服务状态）：

~~~bash
python3 - <<'PY'
import socket, time
CRLF = chr(13) + chr(10)
s = socket.create_connection(("127.0.0.1", 8080), timeout=5)
head = ("POST /v1/runs HTTP/1.1" + CRLF
        + "Host: probe" + CRLF
        + "Authorization: Bearer " + __import__("os").environ["TOKEN"] + CRLF
        + "Content-Type: application/json" + CRLF
        + "Content-Length: 10" + CRLF + CRLF)
s.sendall(head.encode())
time.sleep(32)
print(s.recv(200).decode(errors="replace").splitlines()[0])
s.close()
PY
~~~

断言首行为 HTTP/1.1 504 Gateway Timeout。**不要**用暂停宿主的办法来测 504，除非已准备好继续且确认无并发任务。

## 6. 字段语义专题

### 6.1 completed_pending_ack 与 ack_required

| 事实 | 来源 |
|---|---|
| Completed 事件持久化时把 ack_required 置 true | **facade.rs:7289-7293** |
| 生命周期映射为 Completed→CompletedPendingAck，并产生 ack_required 事件 | **facade.rs:8079-8099**；**runtime.rs:185-198** |
| completed_pending_ack 属于 is_terminal()（不能 cancel，不能再执行） | **runtime.rs:218-225** |
| 但它**仍占准入槽**：板上单槽时不 ack 会出现周期性 429 | **TEST-MATRIX-2026-11-23-26.md:75**；**TEST-REPORT.md:422-437** |
| ack 后 state=completed、ack_required=false，并删除事件明细 | **facade.rs:4578-4610** |
| ack 前置：phase 必须 Running/Quiescing，且等待事件/代理 flush；phase 不符 → 502 not_accepting | **facade.rs:4501-4530** |
| 先判状态：不符 → 502 config；状态通过后 pending_action/recovery 或保留工作 → 502 execution | **facade.rs:4543-4565** |
| ack 成功会清理完成回执、删除事件明细并跑保留清理；重复 ack 幂等 | **facade.rs:4595-4617** |

矩阵判据：state 从 completed_pending_ack → ack → completed；ack 前后 /v1/runtime 的 resource_usage.available_active 应回升（单槽板从 0 回 1）。

### 6.2 messages

快照的 messages 来自原持久请求记录（**facade.rs:8393-8418** 的 record_to_snapshot），语义是**该 run 自己的消息条数/内容**，不是线程累计历史。板上 health run 实测 messages: 0 或 1，**TEST-REPORT.md:437** 明确“是该 run 自己的消息计数，不是线程历史”。矩阵不要用 messages 递增来断言线程历史。

### 6.3 resource_status.online_allowed / profile

| 字段 | 规则 | 来源 |
|---|---|---|
| profile | FSQ_RESOURCE_PROFILE 属于 diagnostic（默认）/full/restricted | **crates/claw-api/src/host.rs:32-59** |
| online_allowed | 只有组限制、独立控制域、内存/swap/pids 等检查全部通过才 true；false 时非诊断 Start 503 并携带对应 message | **src/host.rs:980-1155** |
| diagnostic | 只读诊断：online_allowed=false，message 为 **诊断模式只允许只读健康查询；服务组限制尚未验证**；显式只读技能仍可提交 | **src/host.rs:1002,786-803**；**facade.rs:2772-2783** |
| None | 表示该检查未知（无权读取/未测量），**不是 0 或 false** | **crates/claw-api/src/host.rs:63** |
| 恢复期 | 资源条件失败后即使恢复，也需连续稳定 60 s 才重新允许在线；期间 message 为 **资源条件正在恢复，需连续稳定 60 秒；当前仅提供只读诊断** | **src/host.rs:1388-1416** |

板上实测（诊断 profile）：profile=diagnostic、online_allowed=false、其余检查为 null、peer_profile_matches=true（**.sisyphus/evidence/npu-20261123/full-load-20261126b/probe-hello.json**）。

### 6.4 snapshot_fingerprint

- 内容：sha256: + SHA-256 over **runtime-snapshot-v3** 域 + 配置、agent 上下文上限、provider 身份/能力、bindings profile、工具 profile 指纹、内核绑定指纹、microduck socket 路径（**controller.rs:627-657**）。
- Start 用它向控制器 lease_for；找不到历史快照 → 502 controller（**facade.rs:2943**；**controller.rs:480-499**）。
- Confirm 用它 + sequence 绑定“用户看到的待确认动作”与“当前动作”；不匹配即 409（**src/host.rs:840-857**）。
- 它随 RunAccepted/RunSnapshot/RuntimeEvent/SkillPlanPreview 返回，矩阵应以“同一次 run 的前后指纹一致”为断言。

### 6.5 其他可断言字段

| 字段 | 语义 | 来源 |
|---|---|---|
| replay / dedupe_expires_at | 重放标志/固定重试窗口；重放返回**原记录**的 run_id 与 snapshot_fingerprint | **facade.rs:53-65,2908-2917** |
| pending_action | 待确认/待恢复动作；confirm/cancel 的前置 | **runtime.rs:673-694**；**src/host.rs:840-857** |
| recovery_required | 需要操作者恢复；audit_reference 关联 action | **facade.rs:8393-8418** |
| resource_usage / admission | 当前槽占用；429 判读与 ack 释放的观测点 | **budget.rs:20-25**；**facade.rs:1140-1144** |
| resource_usage_mode | 诊断/普通槽，决定上面数字来自哪套槽 | **src/host.rs:748-757** |
| maintenance | 保留/清理状态；/v1/runtime 只读 | **src/host.rs:760** |
| state | 9 态；终态与“需要操作者”判定见源码 | **runtime.rs:185-233** |

## 7. 端点级“实机验证方法”汇总（可直接复制）

| 端点 | 矩阵 ID | 一条命令（变量见 §4 开头） | 期望 |
|---|---|---|---|
| GET /v1/runtime | H01 | curl -sS -H "$AUTH" "$BASE/v1/runtime" | 200；snapshot_fingerprint 有效；thread_id=headless:<principal> |
| GET /v1/runtime?storage=1 | H02 | curl -sS -H "$AUTH" "$BASE/v1/runtime?storage=1" | 200；storage_status 为对象或 null |
| POST /v1/runs | H04 | 4.2 的 microduck health 提交 | 200；replay=false；返回 run_id |
| GET /v1/runs/{id} | H18 | 4.3 轮询 | 200；终态属于 4 个；ack_required 布尔 |
| GET .../events | H19 | 4.4 的 curl -N | 首帧 event: snapshot；有 id: |
| POST .../confirm | H20 | 4.5 对 completed run | 409 conflict（成功路径 H21 需待确认态） |
| POST .../cancel | H22 | 4.6 对 completed run | 502 config / already terminal |
| POST .../ack | H24 | 4.7 | 200 null；随后 state=completed、ack_required=false |
| GET .../diagnostics | H25 | 4.8 | 200；run_id 一致；actions 数组 |
| POST /v1/skills/preview | H27 | 4.9 | 200；plan_fingerprint 非空；step action=microduck_health |
| GET /healthz | H36 | 4.10 | 404 not_found / unknown endpoint |

## 8. 边界与不可达分支（矩阵必须知道）

1. **无 405**：错误方法返回 404（**unix.rs:159-186** 无 method 分支）。
2. **无 400 invalid run_id**：路径 id 先经 valid_id 过滤，非法即 404；宿主 400 分支经 HTTP 不可达（**unix.rs:189-191**；**src/host.rs:886-899**）。
3. **Ack 不读 body**：发任何 body 都被忽略；不要用 body 断言。
4. **/v1/runtime 只认 storage=1 字面量**（**unix.rs:323-327**）。
5. **路径不做百分号解码**：含百分号的 run_id 直接 404。
6. **Start 成功是 200**，响应 RunAccepted；不要等 201/202。
7. **重放先占槽**：准入满时同身份重放也 429，不保证 200（**facade.rs:2811-2814,2881-2884**）。
8. **resource_limit 429 无 Retry-After**；只有 busy/rate_limit 有。
9. **诊断槽固定 (1,0) 不排队**：诊断 profile 下并发第二个请求立即 429（**facade.rs:1521-1524,2728-2734**）。
10. **max_item_bytes 默认 256 KiB** 使事件流单帧上限=256 KiB，低于 event_page_bytes 512 KiB（**budget.rs:203-225**；**unix.rs:550-554**）。
11. **HTTP body 262144 B 上限压制 8 MiB 多模态上限**；不要设计 >256 KiB 的 HTTP 多模态用例并期望 200。
12. **SSE 心跳 15 s**：短超时会误判“无输出”。
13. **504 不证明后台停止**；必须用原 run_id 查询。
14. **502 是兜底**：既可能是宿主不可达，也可能是 agent/config/tool 等业务失败；判读前先看 code（**unix.rs:139-157**）。
15. **Start 顶层未知字段被忽略**（无 deny_unknown_fields），不能靠多传字段构造 400；400 只能靠类型错、缺必填、坏 JSON 或 Confirm/Cancel/Preview 的未知字段。
16. **recovery_required 不是终态**：**runtime.rs:218-226** 的 is_terminal 只有 cancelled/completed_pending_ack/completed/failed；因此 cancel 对 recovery_required 走恢复决策（409 或 502 execution），ack 则先被状态检查拦成 502 config。
17. **控制 socket 另有一层拒绝**：宿主在控制连接上收到 Start/SkillPreview 会返回 403 forbidden / **控制接口不接受新任务，请使用普通 socket**（**src/host.rs:623-627**）。HTTP 按 op 选 socket，正常网关流量到不了这里，只能手工连 socket 复现。
18. **request_not_admitted 只出现在网关 413 响应体**；facade 内部的 request_not_admitted 标记（**facade.rs:2839-2844**）经宿主 RuntimeErrorInfo 的 5 字段序列化后不可见（**crates/claw-api/src/runtime.rs:477-483**）。

## 9. 缺口、不一致与残留风险

### 9.1 未在源码中找到（需实测确认）

**板卡自 2026-11-29T04:57Z 起离线，下列实机项全部标 BLOCKED**；板恢复后由 lead 按 §4 命令逐条执行。

| 项 | 说明 | 探测方法 |
|---|---|---|
| /healthz | 无路由、无全仓库引用 | H36；返回 404 即证明不存在；存活改用 GET /v1/runtime |
| Confirm 的 200 路径 | 需 waiting_confirmation；HTTP 无入口构造，诊断 profile 不产生 | 先在实机找到会触发 require_confirmation 的工具/策略，轮询 state=waiting_confirmation 后按 4.5 发 |
| Cancel 的 200 路径 | 需 running/待确认且取消前未终态；health run 太快 | 用较长 run 或待确认 run 复现；竞态失败记“未命中窗口” |
| 真实 recovery_required 409 | 需制造不确定副作用（如工具执行中断） | 用可注入失败的 fixture/工具；检查 audit_reference 非空 |
| 事件 resource_limit（429 或 503） | 需 >256 KiB 的事件/快照 | 构造大工具输出或大快照；首帧超限断言 503 resource_limit，宿主事件超限断言 429；两者都无 Retry-After |
| 存储读取失败 / storage_status=null | 旧宿主或磁盘故障 | 用旧版本宿主；当前构建只能断言对象或错误 |

### 9.2 文档与实现不一致

| 不一致 | 实现事实 | 文档事实 | 处理 |
|---|---|---|---|
| GET /v1/runs/{id}/diagnostics | 路由存在（**unix.rs:173-175**），200 可用 | OpenAPI 未声明；**docs/CLAW_RUNTIME_ARCHITECTURE.md:114** 称“公共 HTTP 契约没有 run-diagnostics endpoint” | 以源码为准；矩阵把 H25 记为“实现有、文档缺”，建议后续补文档 |
| POST /v1/skills/preview 的 400/503 | 未知技能→502 tool；源码无 503 分支 | OpenAPI 声明 400“unsupported skill”与 503 | 以源码为准；矩阵按 502/403/400 断言，不断言 503 |
| skills/preview 的 socket | 走普通 socket | OpenAPI 描述正确（“ordinary private socket carries this operation”） | 无需处理 |
| diagnostic 中文措辞 | 当前源码为 **离线模式接受 microduck health 或显式技能；在线模型须先验证服务组限制** | 板上旧构建为 **诊断模式仅接受 microduck health；…**（**TEST-REPORT.md**） | 矩阵断言 code=unavailable，message 用“包含 microduck health”这类弱断言；升级后重采 |
| Ack/Cancel 响应 | JSON null | OpenAPI Empty: type: null | 一致 |

### 9.3 残留风险

| 风险 | 影响 | 缓解 |
|---|---|---|
| 行号随 HEAD 漂移 | 引用失效 | 以采集基线 38ceb4c 为准；升级后按文件+符号重定位 |
| 板上准入额度来自部署配置，不在仓库 | “1/1”不是通用值（源码构造为 min(max_concurrent_runs, active_tasks) + waiting_tasks） | 从 /v1/runtime.resource_usage/admission 读取当次实例；429 断言 code 与 retryable，不要硬编码 1/1 |
| 构建版本差（诊断措辞、错误码集合） | 断言整句会误报 | 断言 code/状态/结构字段；message 只做包含性检查 |
| 确认/取消/恢复真实路径未在板上跑过 | 覆盖缺口；板自 04:57Z 离线 → **BLOCKED** | §9.1 列探测方法；板恢复后由 lead 执行 |
| 32 槽/64 连接上限需并发压测 | 难稳定复现 | 用慢请求占槽；失败记 NOT_TESTED |
| 413 host_frame 边界对 principal/预算长度敏感 | 构造值需按实际账号调整 | 先发 262100 B 试，失败则二分；断言 layer=host_frame 即可 |
| 工作区有他人并发写入 deploy/ | 本文件之外可能变化 | 本文件为独立新文件；不修改其他文件 |

## 10. 验证源清单（全部为本轮实际读取）

| 文件 | 用途 | 关键行 |
|---|---|---|
| services/gateway-rust/src/unix.rs | 路由、认证、状态码、413/429/503/504、SSE、Retry-After | 39-45, 94-157, 159-208, 301-525, 528-706, 821-888, 1373-1421, 3302-3337 |
| crates/claw-api/src/host.rs | 协议常量、profile、resource_status、请求 DTO | 8-14, 32-76, 145-166 |
| crates/claw-api/src/runtime.rs | CommandRequest/校验、状态机、错误码映射、事件、快照 | 81-233, 592-642, 645-757 |
| crates/claw-api/src/skill.rs | 技能调用校验 | 56-61, 210-225 |
| crates/claw-api/src/types.rs | 多模态上限 | 6-10 |
| crates/claw-api/src/error.rs | ClawError Display/幂等冲突消息 | 7-126 |
| crates/claw-runtime/src/facade.rs | 准入、重放、取消、ack、诊断、事件语义 | 53-65, 96-197, 1140-1144, 2728-2734, 2800-2917, 3298-3400, 3456-3540, 4501-4617, 5052-5164, 7289-7293, 8079-8099, 8393-8418 |
| crates/claw-runtime/src/controller.rs | 快照指纹、lease_for | 297-308, 479-508, 627-657 |
| crates/claw-runtime/src/skill_run.rs | 冻结计划、预览结构、未知技能错误、可见性拒绝 | 122-151, 186-319 |
| crates/claw-runtime/src/session.rs | 重放内容比较口径 | 382-404 |
| crates/claw-runtime/src/checkpoint.rs | 诊断动作分页上限（33 行/字节上限） | 2101-2145 |
| crates/claw-runtime/src/projection.rs | RunDiagnostics 字段 | 49-82 |
| crates/claw-runtime/src/storage_budget.rs | StorageStatus 字段 | 130-160 |
| crates/claw-runtime/src/graph.rs | 图写入诊断上限（16 条/9 阶段） | 60-93 |
| crates/claw-runtime/src/services.rs | 准入额度构造 | 877-886 |
| crates/claw-runtime/src/budget.rs | AdmissionSnapshot、ResourceLimits 默认/上限 | 20-25, 189-276 |
| crates/claw-runtime/src/agent/process.rs | ModelContextBudget | 62-76 |
| src/host.rs | 宿主 IO、RuntimeReply、Start gating、confirm/cancel/ack、resource_status、events、预算 | 112-156, 588-663, 722-899, 980-1196, 1388-1528 |
| src/host/provider.rs | microduck health 常量 | 18 |
| docs/specs/claw-http-v1.openapi.json | 公开契约对照（缺 diagnostics） | 13-271, 733-864, 1035-1104 |
| docs/CLAW_RUNTIME_ARCHITECTURE.md | 413 规则、durable identity、确认/事件语义、diagnostics 文档缺口 | 57-83, 73-77 |
| deploy/radxa-zero3w/TEST-REPORT.md | 实机 503/429/ack 证据 | 366-371, 422-437 |
| deploy/radxa-zero3w/tests/history/TEST-MATRIX-2026-11-23-26.md | T18/T20 实机结论 | 71, 73, 75 |
| .sisyphus/evidence/npu-20261123/full-load-20261126b/probe-hello.json | 诊断 profile 响应实测 | 全文件 |
| skills/microduck-health/SKILL.md | preview 探针的合法技能 | 1-27 |

## 11. 覆盖统计（供交付报告引用）

| 维度 | 数量 |
|---|---|
| route() match 分支 | 8（7 条路由 + 1 条 404 兜底），100% |
| 不同 method+path | 9（GET×5、POST×4；3 个动作共享 1 条路由） |
| HTTP 状态码类 | 11（200/400/401/403/404/409/413/429/502/503/504）；无 405/500 |
| 错误 code | 31 个 ClawError 映射 + 8 个网关/宿主本地 = 39 |
| 请求字段 | Start 7、Confirm 3、Cancel 1、Preview 2、query 1 = 14 |
| 响应 schema | 9 类（Runtime、RunAccepted、RunSnapshot、RuntimeEvent、SkillPlanPreview、RunDiagnostics、Error、Empty、payload_limit 附属对象） |
| 响应字段合计（含嵌套一层） | 68 |
| 实机命令 | 11 条端点级 + 15 条状态码级（§5.1） |

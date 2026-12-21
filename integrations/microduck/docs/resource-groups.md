# Linux 资源组示例

这些文件是部署输入，不会自动安装或更改现有服务。`claw-agent.slice` 将宿主和网关放在同一个 cgroup 中：总内存上限 256 MiB、交换空间上限 0、100 ms 周期内最多一个 CPU、最多 64 个任务。任务数包含线程。需要 128 MiB 限额时，将 `80-restricted.conf.example` 作为该 slice 的 drop-in；不要同时运行两套不同的上限配置。

两个服务示例均使用 `LimitNOFILE=256:256`，这是每进程软、硬 FD 上限，不是整个 cgroup 的 FD 总数。示例假定部署者已提供 `claw` 账户、`/opt/claw` 运行包及网关环境文件；应按实际 socket 和身份调整。原厂 robotd 与人工停止路径必须留在 Agent slice 之外。示例没有安装、启动或修改 robotd，也不提供真实设备急停。

程序配置中的 `ResourceLimits.os_memory` 是应用侧限额事实源；示例中的 256/128 MiB 只是初始部署值。改变配置后必须同步部署实际限制并重启，再比较内核中的值；不一致或不可读取时不能声称已限额。

应用检查 cgroup v2 时要求相关路径都是 `domain`；对 cgroup v1 会检查不超过 64 个线程的归属，并在扫描变化或线程离开受限祖先时返回不可用。服务本身不迁移线程，部署时也不能把 cgroup 写权限委派给可能在检查后迁移这些线程的进程，否则一次只读检查不能证明后续归属。

## 在实际服务启动后核对

以下命令只读取现有状态；`robotd.service` 名称应替换为实际服务名，最后一个参数应来自当前应用配置。核对前确认三个 PID 是真实进程，且运行用户可读它们的 `/proc` 信息。

```sh
group=$(systemctl show --property=ControlGroup --value claw-agent.slice)
host=$(systemctl show --property=MainPID --value claw-host.service)
gateway=$(systemctl show --property=MainPID --value claw-gateway.service)
robotd=$(systemctl show --property=MainPID --value robotd.service)
sh integrations/microduck/probes/check-shared-cgroup.sh "$group" "$host" "$gateway" "$robotd" 268435456
```

脚本检查宿主与网关是否都属于同一个实际父组、父组内存/CPU/pids/交换空间限制、两进程的 FD 上限，以及 robotd 是否处在同一父组或可见的共同受限祖先。内核命名空间或进程不可见时返回失败，不能当成隔离成功。该示例严格要求可读的 `memory.swap.max=0`；即使整机 `SwapTotal=0`，若该文件不可用也不会由脚本报通过。应用若采用 `SwapTotal=0` 作为另一种证据，必须实际读到该值，而不能把缺失当作零。脚本还要求当前 `MemAvailable` 至少为配置的组预算加 128 MiB；若组已经使用内存，这一检查可能重复计入已用部分，因而偏保守。它是一个时点的准入检查，不是对未来 128 MiB 空闲内存的内核硬预留；运行中需要持续复核。没有设备实测时不据此声称整板内存验收通过。

## 独立本地 scope 示例

以下示例要求已有可用的 systemd 用户管理器与 cgroup v2 委派。它使用两个 `sleep` 子进程演示一个 OS scope 的共同计数，不启动宿主、网关或 robotd，也不是设备验收。若控制器或委派不可用，命令应失败。

```sh
systemd-run --user --scope --unit="claw-budget-demo-$$" \
  --property=MemoryMax=256M --property=MemorySwapMax=0 \
  --property=CPUQuota=100% --property=CPUQuotaPeriodSec=100ms \
  --property=TasksMax=64 /bin/sh -eu -c '
    ulimit -n 256
    sleep 5 & first=$!
    sleep 5 & second=$!
    group=$(sed -n "s/^0:://p" /proc/self/cgroup)
    test -n "$group"
    test "$(sed -n "s/^0:://p" /proc/$first/cgroup)" = "$group"
    test "$(sed -n "s/^0:://p" /proc/$second/cgroup)" = "$group"
    cat "/sys/fs/cgroup$group/memory.max" "/sys/fs/cgroup$group/cpu.max" "/sys/fs/cgroup$group/pids.max"
    cat "/sys/fs/cgroup$group/memory.current" "/sys/fs/cgroup$group/pids.current"
    wait "$first"; wait "$second"
  '
```

实际服务的两个子 cgroup 和共同父 cgroup 应使用上一节的三个真实 PID 检查；单独为两个进程各设置 256 MiB 不能证明总额为 256 MiB。

## 1 GiB 文件系统限额验证方案

SQLite 页数上限不覆盖 WAL、SHM、临时文件、备份或日志，不能作为 1 GiB 总盘额证明。2026-11-06 的隔离实验在新建的 1 GiB 普通文件上创建 ext4 文件系统，在无网容器内写入合成数据库，实际得到 `SQLITE_FULL`；数据库、WAL、SHM 和临时目录共享该文件系统的限制。实验使用镜像内 Python SQLite 3.40.1，不代表生产 SQLite 3.51.3 或设备文件系统已经验收；文件系统已卸载，测试文件已按单文件核对并删除。命令、空间统计和哈希见 `.sisyphus/evidence/shared-budget-20261105/platform-quota-summary.json`。

以下是另一个尚未在本机执行的离线方案：使用 Docker 对容器可写层的硬配额，不使用 loop 设备、不接触任何现有原始设备，也不挂载用户数据卷。所有数据库、WAL 和 SQLite 临时文件都位于该可写层；只读挂载的探针源码不计入可写数据。必须先确认本机 Docker 的 `overlay2` 位于以 project quota 挂载的 XFS；若不满足，停止并选择其他可证明硬限额的专用文件系统，不能退化为普通无限额卷。Docker Desktop 或远端 daemon 的存储路径不一定能从当前客户端检查，不能仅凭客户端 `findmnt` 认定满足条件。

在已确认是本机 Linux daemon、已有指定镜像且取得实验授权后，可用以下命令创建一个全新、具标签的容器；它不会自动清理，便于保留结果。测试会尝试写到配额边界，应先确认磁盘空间和实验权限。

```sh
image='sha256:c9155318d07341301a78b45ecdd81af2e43b8b297d64e8fd4c5e80d7735607c3'
name='fsq-claw-quota-probe-20261105'
test "$(docker info --format '{{.Driver}}')" = overlay2
docker_root=$(docker info --format '{{.DockerRootDir}}')
test "$(findmnt -n -o FSTYPE -T "$docker_root")" = xfs
opts=$(findmnt -n -o OPTIONS -T "$docker_root")
case ",$opts," in *,pquota,*|*,prjquota,*) ;; *) echo 'XFS project quota unavailable' >&2; exit 1 ;; esac
docker image inspect "$image" >/dev/null
if docker inspect "$name" >/dev/null 2>&1; then echo 'Probe name already exists' >&2; exit 1; fi
docker create --name "$name" --label fsq.claw.quota-probe=20261105 \
  --network none --storage-opt size=1G --env CLAW_QUOTA_PROBE=1 \
  --mount "type=bind,source=$PWD/integrations/microduck/probes/probe-container-disk-quota.py,target=/probe.py,readonly" \
  --entrypoint python3 "$image" /probe.py
docker start -a "$name"
docker inspect --format '{{.State.ExitCode}}' "$name"
docker logs "$name"
```

成功条件是进程退出 0 并记录 `SQLITE_FULL`、已提交块数和数据库/WAL 文件大小；没有达到硬限额、镜像缺 Python SQLite、或存储驱动拒绝 `--storage-opt` 均不是通过。探针数据只在新容器层中，命令不会移动或删除旧文件。若完成证据采集后明确允许清理，先核对标签 `docker inspect --format '{{index .Config.Labels "fsq.claw.quota-probe"}}' "$name"` 必须为 `20261105`，再仅执行 `docker rm "$name"`；不要删除任何已有卷。

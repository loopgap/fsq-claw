# Radxa 密码连接与部署规范

Radxa 的 SSH、SCP、SFTP 和隧道统一使用密码认证。客户端必须显式禁用公钥认证，只允许 `password,keyboard-interactive`；不得生成或安装登录密钥、添加 `authorized_keys`，也不得在密码失败后回退到密钥。此要求同样适用于 AI 代理和外部 SSH 技能。

本文件是本仓库 Radxa 连接流程的操作依据。客户端模板见 [ssh/config.snippet](ssh/config.snippet)，镜像服务端已在 [sshd_config.tmpl](image/templates/sshd_config.tmpl) 设置 `PasswordAuthentication yes` 和 `PubkeyAuthentication no`。

## 连接前核对设备

地址和用户取自已确认的 DHCP/设备记录或 `RADXA_HOST`、`RADXA_USER`；不得猜网段、扫描或把历史 IP 当成当前地址。主机指纹用于核对设备身份，仍须校验：

1. 首次连接或刷机后，在可信串口/物理控制台读取完整指纹，例如 `sudo ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub -E sha256`。该命令只读取设备身份。
2. 在用户自己的终端按下文参数连接；首次登记时仅将 `StrictHostKeyChecking=yes` 改为 `ask`，逐字核对完整指纹，一致后由用户确认。不能只因名称、IP 或“刚刷过机”就接受。
3. 后续固定使用 `StrictHostKeyChecking=yes`。指纹变化立即停止；经可信核对后才精确更新对应的 known_hosts 记录，不自动删除旧记录，不使用 `no`、`accept-new` 或 `UserKnownHostsFile=/dev/null`。

## 客户端固定参数

可把 [客户端片段](ssh/config.snippet) 放在用户 SSH config 的其他通配规则之前，并填写已确认地址。OpenSSH 按先取得的配置值生效；实际部署和代理调用直接传入以下参数，避免旧配置改变认证或复用已有连接。PowerShell 示例：

```powershell
$radxaSshOptions = @(
    '-o', 'PreferredAuthentications=password,keyboard-interactive',
    '-o', 'PubkeyAuthentication=no',
    '-o', 'PasswordAuthentication=yes',
    '-o', 'KbdInteractiveAuthentication=yes',
    '-o', 'IdentityAgent=none',
    '-o', 'BatchMode=no',
    '-o', 'StrictHostKeyChecking=yes',
    '-o', 'UpdateHostKeys=no',
    '-o', 'NumberOfPasswordPrompts=1',
    '-o', 'ControlMaster=no',
    '-o', 'ControlPath=none'
)
# RADXA_USER 和 RADXA_HOST 必须先填为已确认值；密码不放在环境变量中。
ssh @radxaSshOptions -l $env:RADXA_USER $env:RADXA_HOST
```

只读预检可在末尾追加 `'uname -m; cat /etc/os-release'`。登录密码由用户在 OpenSSH 原生提示中输入；keyboard-interactive 的多轮挑战也由用户直接回应。不得把密码放到聊天、工具调用参数、脚本、命令行、环境变量、日志或仓库，不使用 sshpass/临时明文 askpass 文件，不录制密码输入。认证失败应报告错误并停止，不猜密码或自动重试。

先用 `ssh -G @radxaSshOptions -l $env:RADXA_USER $env:RADXA_HOST` 本地展开参数，检查 `preferredauthentications`、`pubkeyauthentication`、`batchmode`、`stricthostkeychecking`、`identityagent` 和 `controlpath`。`ssh -G` 不建立连接，不代表设备可达或密码有效。

## 本地参数回归

在装有 Python、Bash 和 OpenSSH 的 POSIX 环境，从仓库根运行 `python3 -B deploy/radxa-zero3w/tests/test_password_ssh.py -v`。测试只展开配置并使用 SSH 替身，不建立连接。Windows 可先运行 `python -B deploy/radxa-zero3w/tests/test_password_ssh.py PasswordSshTests.test_config -v`；完整隧道检查需要 Bash，缺少前置工具应明确失败，不能记作通过。

主线 [quality.yml](../../.github/workflows/quality.yml) 在 Linux 的 Python 步骤运行完整测试，在 Windows `pc-agent` 的 Python 步骤仅运行配置测试；两者复用现有测试证据入口，失败会使所属 job 失败。执行器必须提供 OpenSSH，Linux 还须提供 Bash，缺失时不跳过。现有本地 `python-embodied-test` 只发现 embodied 测试目录，不包含本 SSH 回归；本地仍需显式运行上述命令。CI 接线或本地参数通过都不表示设备密码、传包和隧道端到端已验收。

## 传包、隧道与验收

SCP/SFTP 使用同一组 `-o` 参数，密码仍由用户交互输入。传包是远端写入，须先取得该次目标目录与文件范围的授权；可沿用以下形式：

```powershell
scp @radxaSshOptions ./bundle.tar.gz "${env:RADXA_USER}@${env:RADXA_HOST}:/tmp/"
sftp @radxaSshOptions "${env:RADXA_USER}@${env:RADXA_HOST}"
```

隧道入口 [gateway-tunnel.sh](ssh/gateway-tunnel.sh) 对别名和直连地址都强制相同认证参数，并显式使用 `SessionType=default` 和 `-T`，让端口发现 helper 执行且不分配终端，不受旧配置的 `SessionType none` 影响。目标地址前的 `--` 结束选项解析，地址不能被解释为额外 SSH 选项。Gateway LAN HTTPS 与旧 loopback 隧道的适用边界见 [FLASHING.md](FLASHING.md) 和 [SKYDIVE-CONSOLE.md](SKYDIVE-CONSOLE.md)；不要为连通而修改监听或认证配置。

Bash/Zsh 也可在仓库根目录直接指定已核对的配置文件，例如 `ssh -F deploy/radxa-zero3w/ssh/config.snippet zero3`、`scp -F deploy/radxa-zero3w/ssh/config.snippet ./bundle.tar.gz zero3:/tmp/`。使用 `radxa-ip` 前先在本机副本填入已确认地址；不要把 PowerShell 的 `@radxaSshOptions` 语法复制到 Bash。

后续按 [部署分层](../README.md)、[板端安装说明](payload/README.md) 执行已授权范围：比对包哈希、架构和构建身份，运行 preflight、健康探测并保存退出码及脱敏输出。服务变更、安装和重启需要对应授权，非幂等外部副作用不得自动重试。SSH 登录或健康探测成功不等于实机性能、标定、物理安全或 HIL 通过。

旧全局技能的 `board-probe.ps1` / `board-exec.ps1` 若仍使用 `BatchMode=yes` 或 `accept-new`，不能用于本 Radxa 流程；使用本规范的交互命令。不得为迁就旧工具启用密钥认证。

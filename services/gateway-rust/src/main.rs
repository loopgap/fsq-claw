#[cfg(unix)]
mod transport;
#[cfg(unix)]
mod unix;

const HELP: &str = "\
claw-gateway：将 HTTP 请求转发给无界面宿主

用法：claw-gateway [--help | --version]

启动前设置以下环境变量：
  FSQ_GATEWAY_SOCKET       claw serve 的私有 socket 绝对路径
  FSQ_GATEWAY_PRINCIPAL    与 claw serve --principal 相同的操作者身份
  FSQ_GATEWAY_TOKEN        HTTP 客户端使用的 Bearer 凭据
  FSQ_GATEWAY_LISTEN       监听地址，默认 127.0.0.1:49271
  FSQ_GATEWAY_LISTEN_STATE 可选实际监听地址状态文件，例如 /run/claw-agent/gateway-listen
  FSQ_GATEWAY_TLS_CERT     局域网 HTTPS 证书链 PEM 文件
  FSQ_GATEWAY_TLS_KEY      HTTPS 私钥 PEM 文件（仅进程用户可读）
  FSQ_RESOURCE_PROFILE     diagnostic（默认）、full 或 restricted；须与宿主一致

可选模型转发同时设置 FSQ_GATEWAY_MODEL_SOCKET 和 FSQ_GATEWAY_MODEL_URL，
以及可选的 FSQ_GATEWAY_MODEL_TOKEN。先用 GET /v1/runtime 检查连接；
默认仅允许只读健康查询；在线模型需要实际验证服务组限制和控制域隔离。
非 loopback 监听只能使用私有局域网 IP 和上述 HTTPS 证书；公网及通配地址会拒绝。
设置状态文件后，端口占用会退避换用 49272-49367，并发布实际地址。
完整示例见仓库 README.md 和 services/gateway-rust/README.md。";

fn information(mut args: impl Iterator<Item = std::ffi::OsString>) -> Option<&'static str> {
    match (
        args.next().as_deref().and_then(|arg| arg.to_str()),
        args.next(),
    ) {
        (Some("--help" | "-h"), None) => Some(HELP),
        (Some("--version" | "-V"), None) => {
            Some(concat!("claw-gateway ", env!("CARGO_PKG_VERSION")))
        }
        _ => None,
    }
}

fn main() -> anyhow::Result<()> {
    if let Some(message) = information(std::env::args_os().skip(1)) {
        println!("{message}");
        return Ok(());
    }
    run()
}

#[cfg(unix)]
#[tokio::main]
async fn run() -> anyhow::Result<()> {
    unix::run().await
}

#[cfg(not(unix))]
fn run() -> anyhow::Result<()> {
    anyhow::bail!("claw-gateway requires Unix domain sockets")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_and_version_do_not_require_configuration() {
        let info = |args: &[&str]| information(args.iter().copied().map(std::ffi::OsString::from));
        assert_eq!(info(&["--help"]), Some(HELP));
        assert_eq!(info(&["-h"]), Some(HELP));
        assert_eq!(
            info(&["--version"]),
            Some(concat!("claw-gateway ", env!("CARGO_PKG_VERSION")))
        );
        assert_eq!(info(&["-V"]), info(&["--version"]));
        assert_eq!(info(&[]), None);
        assert_eq!(info(&["--help", "extra"]), None);
    }
}

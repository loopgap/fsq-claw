//! Claw - AI Agent Runtime

// Use mimalloc for better performance
#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use clap::Parser;
#[cfg(feature = "tui")]
use claw_api::Provider;
#[cfg(feature = "tui")]
use claw_tui::App;
#[cfg(feature = "tui")]
use crossterm::{
    event::DisableMouseCapture,
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
#[cfg(feature = "tui")]
use ratatui::{Terminal, backend::CrosstermBackend};
#[cfg(feature = "tui")]
use std::sync::Arc;
#[cfg(feature = "log-env-filter")]
use tracing_subscriber::EnvFilter;

#[cfg(feature = "tui")]
struct TerminalRestoreGuard {
    active: bool,
}

#[cfg(feature = "tui")]
impl TerminalRestoreGuard {
    fn armed() -> Self {
        Self { active: true }
    }

    fn restore(&mut self) -> std::io::Result<()> {
        let raw_mode = disable_raw_mode();
        let mut stdout = std::io::stdout();
        let screen = execute!(stdout, LeaveAlternateScreen, DisableMouseCapture);
        if raw_mode.is_ok() && screen.is_ok() {
            self.active = false;
        }
        raw_mode.and(screen)
    }
}

#[cfg(feature = "tui")]
impl Drop for TerminalRestoreGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = disable_raw_mode();
            let mut stdout = std::io::stdout();
            let _ = execute!(stdout, LeaveAlternateScreen, DisableMouseCapture);
        }
    }
}

mod chat;
mod cli;
mod commands;
mod facade_cli;
#[cfg(all(unix, feature = "headless"))]
mod host;
mod skill;
mod tui_launcher;

use cli::Cli;
#[cfg(any(
    feature = "cloud-providers",
    feature = "tui",
    all(unix, feature = "headless")
))]
use cli::Commands;

fn init_tracing() {
    #[cfg(feature = "log-env-filter")]
    {
        tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .with_env_filter(EnvFilter::from_default_env())
            .init();
    }

    #[cfg(not(feature = "log-env-filter"))]
    {
        tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .init();
    }
}

/// Build tokio runtime with embedded-aware thread count
fn build_tokio_runtime() -> tokio::runtime::Runtime {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder.enable_all();

    if matches!(
        commands::runtime_profile(),
        claw_runtime::RuntimeProfile::EmbeddedAgent
    ) {
        use claw_config::constants::EMBEDDED_TOKIO_WORKER_THREADS;
        builder.worker_threads(EMBEDDED_TOKIO_WORKER_THREADS);
        eprintln!("[embedded] tokio worker threads limited to {EMBEDDED_TOKIO_WORKER_THREADS}");
    }

    builder.build().expect("Failed to build tokio runtime")
}

fn main() -> anyhow::Result<()> {
    let rt = build_tokio_runtime();
    rt.block_on(async_main())
}

async fn async_main() -> anyhow::Result<()> {
    init_tracing();

    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            // 对齐旧脚本基准的退出语义（docs/deploy/monitor-contract.md:19
            // "用法错误 → 64"；health-probe.sh -h 退 0；deploy-bundle.sh 用法
            // 错误退 64）：
            // 1) --version / --help 是正常输出（health-probe.sh binary_alive 依赖
            //    `claw --version` 退 0），打印后退出 0；
            // 2) 用法错误（未知旗标、缺值、未知子命令等）一律退 64；
            // 3) Io/Format 等内部错误保持 anyhow 路径退出 1。
            // 判定按 ErrorKind 分类：clap 4.6 的 Usage 上下文对部分用法错误
            // （InvalidValue 缺值）根本不插入，且文本以 bin 文件名开头
            // （claw.exe/claw 随调用方式变化）并带 ANSI 样式——文本匹配两处都
            // 不可靠（对拍轮 mismatch 2/3 实证），因此不做文本匹配。
            // 注意：这使全部子命令的用法错误统一退 64（此前 anyhow 路径退 1），
            // 行为变化已登记。
            match error.kind() {
                clap::error::ErrorKind::DisplayHelp
                | clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
                | clap::error::ErrorKind::DisplayVersion => {
                    println!("{}", error.render());
                    std::process::exit(0);
                }
                clap::error::ErrorKind::InvalidValue
                | clap::error::ErrorKind::UnknownArgument
                | clap::error::ErrorKind::InvalidSubcommand
                | clap::error::ErrorKind::NoEquals
                | clap::error::ErrorKind::ValueValidation
                | clap::error::ErrorKind::TooManyValues
                | clap::error::ErrorKind::TooFewValues
                | clap::error::ErrorKind::WrongNumberOfValues
                | clap::error::ErrorKind::ArgumentConflict
                | clap::error::ErrorKind::MissingRequiredArgument
                | clap::error::ErrorKind::MissingSubcommand
                | clap::error::ErrorKind::InvalidUtf8 => {
                    eprintln!("{error}");
                    std::process::exit(64);
                }
                _ => return Err(error.into()),
            }
        }
    };

    match cli.command {
        #[cfg(all(unix, feature = "headless"))]
        Commands::Serve {
            socket,
            principal,
            model_socket,
            microduck_socket,
            microduck_agent_socket,
            allow_motion,
        } => {
            host::serve(
                socket,
                principal,
                model_socket,
                microduck_socket,
                microduck_agent_socket,
                allow_motion,
            )
            .await
        }
        #[cfg(feature = "cloud-providers")]
        Commands::Chat { model } => {
            let mut config = commands::load_config()?;
            commands::load_credentials_to_config(&mut config)?;
            chat::run(config, model).await
        }
        #[cfg(feature = "tui")]
        Commands::Tui => {
            use crossterm::event::EnableMouseCapture;
            let config_path = claw_config::Config::default_path();
            let mut config = commands::load_config()?;
            commands::load_credentials_to_config(&mut config)?;

            let model_name = config.agent.model.clone();

            let provider: Arc<dyn Provider> = chat::select_provider(&model_name, &config)?;

            let services = Arc::new(
                claw_runtime::RuntimeServices::start(&config, commands::runtime_profile()).await?,
            );
            services
                .session_manager()
                .ensure_session("tui-session", "TUI Session")
                .await?;
            let controller = Arc::new(claw_runtime::RuntimeController::new(
                config_path.clone(),
                config.clone(),
                Arc::clone(&provider),
                services.runtime_bindings(),
                Arc::new(|candidate| {
                    crate::chat::select_provider(&candidate.agent.model, candidate)
                        .map_err(|error| claw_api::ClawError::Provider(error.to_string()))
                }),
            )?);
            let facade =
                claw_runtime::RuntimeFacade::new(Arc::clone(&controller), Arc::clone(&services));
            facade.initialize().await?;

            let (event_tx, event_rx) = tokio::sync::mpsc::channel(100);
            let mut app = App::with_sender(event_tx)
                .with_controller(Arc::clone(&controller))
                .with_facade(Arc::clone(&facade))
                .with_session_manager(Arc::clone(services.session_manager()));

            // Apply TUI settings from config
            app.apply_tui_settings(
                &config.tui.theme,
                config.tui.sidebar_visible,
                config.tui.sidebar_width,
                &config.tui.split_mode,
                &config.tui.active_panel,
                config.tui.show_welcome,
            );

            // Apply display config (参考 hermes-agent 的配置驱动显示)
            app.apply_display_config(
                true, // streaming
                config.tui.show_timestamps,
                config.tui.compact_mode,
                config.tui.notification_sound,
            );

            if !config_path.exists() {
                app.ui.setup_wizard = Some(claw_tui::startup::SetupWizard::first_run());
            }

            let original_hook = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |panic_info| {
                let _ = disable_raw_mode();
                let mut stdout = std::io::stdout();
                let _ = execute!(stdout, LeaveAlternateScreen, DisableMouseCapture);
                original_hook(panic_info);
            }));

            let session_result: anyhow::Result<()> = async {
                let mut restore_guard = TerminalRestoreGuard::armed();
                enable_raw_mode()?;
                let mut stdout = std::io::stdout();
                execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
                let backend = CrosstermBackend::new(stdout);
                let mut terminal = Terminal::new(backend)?;

                let run_result = tui_launcher::run_tui(&mut terminal, &mut app, event_rx).await;
                let restore_result = restore_guard.restore();
                let cursor_result = terminal.show_cursor();
                restore_result?;
                cursor_result?;
                run_result?;
                Ok(())
            }
            .await;
            let shutdown_result: anyhow::Result<()> = facade.shutdown().await.map_err(Into::into);
            match (session_result, shutdown_result) {
                (Ok(()), Ok(())) => Ok(()),
                (Err(error), Ok(())) => Err(error),
                (Ok(()), Err(error)) => Err(error),
                (Err(session_error), Err(shutdown_error)) => Err(anyhow::anyhow!(
                    "TUI session failed: {session_error}; runtime shutdown also failed: {shutdown_error}"
                )),
            }
        }
        _ => commands::dispatch(cli.command).await,
    }
}

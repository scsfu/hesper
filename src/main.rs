//! Hesper 主入口：M1a/M1b 无头 CLI 验收与 M2+ GTK4 桌面启动分发。

#[cfg(feature = "gui")]
mod app;
mod cli;
#[cfg(feature = "gui")]
mod idle_inhibit;
#[cfg(feature = "gui")]
mod mpris;

use clap::Parser;
use cli::{Cli, RootCommand, run_smoke};
use tracing_subscriber::EnvFilter;

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let parsed = Cli::parse();
    match parsed.command {
        Some(RootCommand::Smoke { action }) => {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(run_smoke(action))
        }
        None => {
            #[cfg(feature = "gui")]
            {
                app::run_gui()
            }
            #[cfg(not(feature = "gui"))]
            {
                anyhow::bail!(
                    "当前为 M1 无头 CLI 构建（未启用 `gui` feature）；请运行 `hesper smoke play-local --help`"
                );
            }
        }
    }
}

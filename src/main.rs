//! Hesper 主入口：M1a/M1b 无头 CLI 验收与 M2+ GTK4 桌面启动分发。

mod cli;

use clap::Parser;
use cli::{Cli, RootCommand, run_smoke};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let parsed = Cli::parse();
    match parsed.command {
        Some(RootCommand::Smoke { action }) => run_smoke(action).await,
        None => {
            #[cfg(feature = "gui")]
            {
                anyhow::bail!("M2 桌面界面尚未装配（请使用 `hesper smoke play-local ...`）");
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

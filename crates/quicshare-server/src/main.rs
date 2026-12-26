use std::path::PathBuf;

use clap::Parser;
use quicshare_server::config::ServerConfig;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "quicshare-server",
    version,
    about = "Optional self-hosted QuicShare relay and encrypted storage server"
)]
struct Cli {
    /// Optional path to a TOML configuration file.
    #[arg(long, env = "QUICSHARE_SERVER_CONFIG")]
    config: Option<PathBuf>,
}

fn banner() -> String {
    format!(
        "quicshare-server {} (core {})",
        env!("CARGO_PKG_VERSION"),
        quicshare_core::version()
    )
}

#[tokio::main]
async fn main() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();

    let cli = Cli::parse();
    tracing::info!("{}", banner());

    let cfg = match ServerConfig::load(cli.config.as_deref()) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(1);
        }
    };

    if let Err(err) = quicshare_server::run_server(cfg).await {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banner_includes_name_and_core_version() {
        let text = banner();
        assert!(text.contains("quicshare-server"));
        assert!(text.contains(quicshare_core::version()));
    }
}

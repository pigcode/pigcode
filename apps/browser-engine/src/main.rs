//! Standalone entry point for the `pigcode-browser-engine` CEF OSR Sidecar binary.

use std::path::PathBuf;

use clap::Parser;
use tracing::info;

#[derive(Debug, Parser)]
#[command(
    name = "pigcode-browser-engine",
    about = "Pigcode isolated CEF OSR browser sidecar engine"
)]
struct Cli {
    /// Local IPC socket path connecting back to `pigcode-desktop` or headless `pigcode-host`.
    #[arg(long)]
    socket: Option<PathBuf>,

    /// Run without attaching to a Desktop GPU surface (headless remote Linux/NAS fallback).
    #[arg(long, default_value_t = false)]
    headless: bool,

    /// CEF M128+ `root_cache_path` (all per-profile caches must be direct children of this directory).
    #[arg(long)]
    root_cache_path: Option<PathBuf>,

    /// Print capabilities JSON and exit (used by Desktop/Host health probing).
    #[arg(long, default_value_t = false)]
    probe: bool,
}

fn main() {
    let cli = Cli::parse();
    if cli.probe {
        let payload = serde_json::json!({
            "engine": "pigcode-browser-engine",
            "version": env!("CARGO_PKG_VERSION"),
            "cefRuntimeLinked": cfg!(feature = "cef-runtime"),
            "zeroPortCdp": true,
            "osrAlloyStyle": true,
            "proprietaryCodecs": false,
            "headlessSupported": true,
        });
        println!("{payload}");
        return;
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    info!(
        socket = ?cli.socket,
        headless = cli.headless,
        root_cache_path = ?cli.root_cache_path,
        cef_runtime = cfg!(feature = "cef-runtime"),
        "pigcode-browser-engine sidecar initialized"
    );

    #[cfg(not(feature = "cef-runtime"))]
    {
        tracing::warn!(
            "built without `--features cef-runtime`; runtime CEF binary loader not linked in this build"
        );
    }
}

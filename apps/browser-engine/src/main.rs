//! Standalone entry point for the `pigcode-browser-engine` CEF OSR Sidecar binary.

use std::path::PathBuf;

use clap::Parser;
use pigcode_browser_engine::{CefOsrConfig, probe_cef_runtime, start_browser_engine_server};
use tracing::{error, info};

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

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    if cli.probe {
        let probe = probe_cef_runtime();
        let payload = serde_json::json!({
            "engine": "pigcode-browser-engine",
            "version": env!("CARGO_PKG_VERSION"),
            "cefRuntimeLinked": probe.cef_feature_compiled,
            "cefDynamicLibraryPresent": probe.dynamic_library_present,
            "cefRuntimeDir": probe.runtime_dir,
            "zeroPortCdp": probe.zero_port_cdp,
            "osrAlloyStyle": true,
            "proprietaryCodecs": probe.proprietary_codecs,
            "headlessSupported": true,
            "installGuidance": probe.install_guidance,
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

    let socket = cli
        .socket
        .unwrap_or_else(|| std::env::temp_dir().join("pigcode-browser-engine.sock"));
    let root_cache = cli
        .root_cache_path
        .unwrap_or_else(|| std::env::temp_dir().join("pigcode-browser-cache"));
    let config = CefOsrConfig::compliant(root_cache, cli.headless);

    info!(
        socket = %socket.display(),
        headless = cli.headless,
        cef_runtime = cfg!(feature = "cef-runtime"),
        "starting pigcode-browser-engine sidecar server"
    );

    match start_browser_engine_server(socket, config).await {
        Ok(handle) => {
            if let Err(err) = tokio::signal::ctrl_c().await {
                error!(error = %err, "failed awaiting ctrl-c");
            }
            handle.shutdown().await;
        }
        Err(err) => {
            error!(error = %err, "failed to start pigcode-browser-engine server");
            std::process::exit(1);
        }
    }
}

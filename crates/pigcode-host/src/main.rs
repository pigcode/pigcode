use std::path::PathBuf;

use clap::{Parser, Subcommand};
use pigcode_host::{HostConfig, HostRuntime};
use pigcode_protocol::HostId;

#[derive(Debug, Parser)]
#[command(name = "pigcode", version, about = "Pigcode headless host CLI")]
struct Cli {
    /// Profile directory that identifies this host instance.
    #[arg(long)]
    profile_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Print host summary as JSON.
    Status,
}

fn main() {
    let cli = Cli::parse();
    let mut cfg = HostConfig::local_default();
    if let Some(dir) = cli.profile_dir {
        cfg.profile_dir = dir;
        cfg.host_id = HostId("custom".into());
    }
    let host = HostRuntime::new(cfg);

    match cli.command {
        Command::Status => {
            let summary = host.summary();
            let json = serde_json::to_string_pretty(&summary)
                .unwrap_or_else(|err| format!("{{\"error\":\"{err}\"}}"));
            println!("{json}");
        }
    }
}

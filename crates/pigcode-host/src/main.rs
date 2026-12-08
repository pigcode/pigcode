use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr;
use std::time::Duration;

use clap::{Args, Parser, Subcommand, ValueEnum};
use pigcode_host::admin_socket::{AdminClientError, AdminSocketClient};
use pigcode_host::config::resolve_profile_dir;
use pigcode_host::{HostConfig, HostRuntime, HostStartOptions, capture_login_shell_path};
use pigcode_protocol::admin::HostStopParams;
use pigcode_protocol::domain::{DeviceId, DeviceRole};
use pigcode_protocol::methods::{
    DevicesRevokeParams, HostSetNameParams, PairingCancelParams, PairingConfirmParams,
    PairingStartParams, RelayTestAndSaveParams,
};
use pigcode_protocol::pairing::HandshakeStage;
use pigcode_protocol::relay::RelayHostLifecycleState;
use qrcode::QrCode;
use qrcode::render::unicode;
use serde::Serialize;
use serde_json::json;
use tracing_subscriber::EnvFilter;

/// Polling interval while interactively waiting for a peer during `pigcode pair`.
const PAIR_POLL_INTERVAL: Duration = Duration::from_millis(300);

#[derive(Debug, Parser)]
#[command(
    name = "pigcode",
    version,
    about = "Pigcode headless host daemon and local control CLI"
)]
struct Cli {
    /// Profile directory identifying this host instance (overrides PIGCODE_PROFILE_DIR).
    #[arg(long, global = true)]
    profile_dir: Option<PathBuf>,

    /// Output structured JSON to stdout.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Start the headless Pigcode host runtime in the foreground.
    Start(StartArgs),

    /// Verify the installed Chromium renderer using an isolated local page.
    BrowserCheck,

    /// Query the running host status over the local admin socket.
    Status,

    /// Query or update the host display name (`host.setName`).
    Name {
        /// New display name for this host. Omit to display the current name.
        display_name: Option<String>,
    },

    /// Inspect, configure, or clear the Relay v1 connection.
    Relay {
        #[command(subcommand)]
        action: RelayAction,
    },

    /// Start or manage Mobile / Desktop pairing sessions.
    Pair(PairArgs),

    /// List paired devices and their live connection status.
    Devices,

    /// Revoke a paired device immediately (`devices.revoke`).
    Revoke {
        /// Target device ID (64-char hex fingerprint).
        device_id: String,

        /// Skip any confirmation prompt (accepted for script compatibility).
        #[arg(long, short = 'y')]
        yes: bool,
    },

    /// Gracefully stop the running host instance (`host.stop`).
    Stop {
        /// Lifecycle departure state reported to the Relay (`exited`, `restarting`, or `sleeping`).
        #[arg(long, value_enum, default_value_t = CliStopReason::Exited)]
        reason: CliStopReason,
    },
}

#[derive(Debug, Args)]
struct StartArgs {
    /// Override the persisted host display name on startup.
    #[arg(long)]
    name: Option<String>,

    /// LAN WebSocket listening port (`0..=65535`) or `off` to disable LAN listening.
    #[arg(long, value_name = "PORT|off")]
    lan_port: Option<LanPortArg>,

    /// Skip probing the login shell for `PATH` on POSIX systems.
    #[arg(long)]
    no_shell_env: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LanPortArg {
    Port(u16),
    Off,
}

impl LanPortArg {
    const fn into_option(self) -> Option<u16> {
        match self {
            Self::Port(port) => Some(port),
            Self::Off => None,
        }
    }
}

impl FromStr for LanPortArg {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("off")
            || trimmed.eq_ignore_ascii_case("none")
            || trimmed.eq_ignore_ascii_case("disabled")
        {
            return Ok(Self::Off);
        }
        trimmed
            .parse::<u16>()
            .map(Self::Port)
            .map_err(|_| format!("invalid --lan-port `{raw}`: expected 0..=65535 or `off`"))
    }
}

#[derive(Debug, Subcommand)]
enum RelayAction {
    /// Show sanitized Relay configuration and live connection state.
    #[command(alias = "status")]
    View,

    /// Probe, seal (`local:v1:`), persist, and connect to a Relay v1 endpoint.
    Set {
        /// Relay WebSocket URL (e.g. `wss://relay.example.com/ws/v1/connect`).
        url: String,

        /// Relay authentication token (or set `PIGCODE_RELAY_TOKEN`, or pass via stdin).
        #[arg(long, env = "PIGCODE_RELAY_TOKEN")]
        token: Option<String>,

        /// Read the Relay authentication token from stdin instead of command-line arguments.
        #[arg(long)]
        token_stdin: bool,
    },

    /// Disconnect from the Relay and clear persisted Relay credentials.
    Clear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliDeviceRole {
    Mobile,
    Desktop,
}

impl From<CliDeviceRole> for DeviceRole {
    fn from(value: CliDeviceRole) -> Self {
        match value {
            CliDeviceRole::Mobile => Self::Mobile,
            CliDeviceRole::Desktop => Self::Desktop,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliStopReason {
    Exited,
    Restarting,
    Sleeping,
}

impl From<CliStopReason> for RelayHostLifecycleState {
    fn from(value: CliStopReason) -> Self {
        match value {
            CliStopReason::Exited => Self::Exited,
            CliStopReason::Restarting => Self::Restarting,
            CliStopReason::Sleeping => Self::Sleeping,
        }
    }
}

#[derive(Debug, Args)]
struct PairStartFlags {
    /// Device role for the pairing invitation (`mobile` or `desktop`). Defaults to `mobile`.
    #[arg(long, value_enum)]
    role: Option<CliDeviceRole>,

    /// Shorthand for `--role desktop`.
    #[arg(long, conflicts_with = "role")]
    desktop: bool,

    /// Pairing invitation lifetime in seconds (defaults to 180).
    #[arg(long)]
    ttl: Option<u64>,

    /// Also print the raw JSON pairing payload.
    #[arg(long)]
    show_raw: bool,

    /// Print the pairing payload and exit without waiting for interactive approval.
    #[arg(long)]
    no_wait: bool,
}

impl PairStartFlags {
    fn resolved_role(&self) -> DeviceRole {
        if self.desktop {
            DeviceRole::Desktop
        } else {
            self.role.map_or(DeviceRole::Mobile, DeviceRole::from)
        }
    }
}

#[derive(Debug, Args)]
struct PairArgs {
    #[command(subcommand)]
    action: Option<PairAction>,

    #[command(flatten)]
    start: PairStartFlags,
}

#[derive(Debug, Subcommand)]
enum PairAction {
    /// Start a new pairing invitation (same as running `pigcode pair` directly).
    Start(PairStartFlags),

    /// Inspect the active pairing session and 6-digit verification code.
    View,

    /// Confirm an active pairing attempt using its 6-digit verification code.
    /// Accepts either `<CODE>` (active session) or `<SESSION_ID> <CODE>`.
    Confirm {
        /// Either `<SESSION_ID>` (when `<CODE>` is also passed) or the 6-digit `<CODE>`.
        first: String,

        /// 6-digit verification code when `<SESSION_ID>` is passed as the first argument.
        second: Option<String>,

        /// Explicit pairing session ID (alternative to positional `<SESSION_ID>`).
        #[arg(long)]
        session_id: Option<String>,
    },

    /// Cancel the active pairing session.
    Cancel {
        /// Optional pairing session ID to cancel.
        #[arg(long)]
        session_id: Option<String>,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    init_tracing(&cli.command);

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            emit_error(
                cli.json,
                &format!("failed to initialize async runtime: {err}"),
            );
            return ExitCode::FAILURE;
        }
    };

    runtime.block_on(run_cli(cli))
}

fn init_tracing(command: &Command) {
    let default_level = match command {
        Command::Start(_) => "info",
        _ => "warn",
    };
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_level));

    // Always log to stderr so stdout remains clean for `--json`, QR codes, and URIs.
    if let Err(err) = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .try_init()
    {
        let _ignored = err;
    }
}

async fn run_cli(cli: Cli) -> ExitCode {
    let profile_dir = match resolve_profile_dir(cli.profile_dir.as_deref()) {
        Ok(dir) => dir,
        Err(err) => {
            emit_error(cli.json, &format!("failed to resolve profileDir: {err}"));
            return ExitCode::FAILURE;
        }
    };

    match cli.command {
        Command::Start(args) => cmd_start(profile_dir, args, cli.json).await,
        Command::BrowserCheck => match browser_check().await {
            Ok(path) => {
                if cli.json {
                    println!(
                        "{}",
                        json!({"renderer":"CEF","javascript":true,"javascriptDialog":true,"engine":path})
                    );
                } else {
                    println!("CEF 页面交互已通过 {}", path.display());
                }
                ExitCode::SUCCESS
            }
            Err(err) => {
                emit_error(cli.json, &err);
                ExitCode::FAILURE
            }
        },
        Command::Status => cmd_status(profile_dir, cli.json).await,
        Command::Name { display_name } => cmd_name(profile_dir, display_name, cli.json).await,
        Command::Relay { action } => cmd_relay(profile_dir, action, cli.json).await,
        Command::Pair(args) => cmd_pair(profile_dir, args, cli.json).await,
        Command::Devices => cmd_devices(profile_dir, cli.json).await,
        Command::Revoke { device_id, yes: _ } => cmd_revoke(profile_dir, device_id, cli.json).await,
        Command::Stop { reason } => cmd_stop(profile_dir, reason.into(), cli.json).await,
    }
}

async fn browser_check() -> Result<PathBuf, String> {
    let engine =
        pigcode_browser_engine::discover_cef_sidecar_executable().ok_or("未找到配套 CEF 引擎")?;
    let scratch = tempfile::tempdir().map_err(|err| err.to_string())?;
    let mut config = HostConfig::local_default();
    config.profile_dir = scratch.path().to_owned();
    config.db_path = None;
    let mut opts = HostStartOptions::new(config);
    opts.lan_config_override = Some(None);
    opts.mcp_scan_roots_override = Some(Default::default());
    opts.skill_scan_roots_override = Some(Default::default());
    let mut host = HostRuntime::start_with_options(opts)
        .await
        .map_err(|err| err.to_string())?;
    let result = host
        .computer_use()
        .ok_or("浏览器服务不可用")?
        .verify_cef_renderer()
        .await;
    host.shutdown().await;
    result.map(|()| engine)
}

async fn cmd_start(profile_dir: PathBuf, args: StartArgs, json_out: bool) -> ExitCode {
    let mut config = match HostConfig::resolve(Some(&profile_dir)) {
        Ok(cfg) => cfg,
        Err(err) => {
            emit_error(json_out, &format!("invalid host configuration: {err}"));
            return ExitCode::FAILURE;
        }
    };

    if let Some(lan_port) = args.lan_port {
        config.lan_port = lan_port.into_option();
    }

    if !args.no_shell_env {
        config.shell_path = capture_login_shell_path().await;
    }

    let mut start_opts = HostStartOptions::new(config);
    if let Some(name) = args.name {
        let trimmed = name.trim().to_owned();
        if trimmed.is_empty() {
            emit_error(json_out, "--name must not be empty");
            return ExitCode::FAILURE;
        }
        start_opts.explicit_display_name = Some(trimmed);
    }

    let runtime = match HostRuntime::start_with_options(start_opts).await {
        Ok(rt) => rt,
        Err(err) => {
            emit_error(json_out, &format!("failed to start Pigcode host: {err}"));
            return ExitCode::FAILURE;
        }
    };

    let summary = runtime.summary();
    let lan_addr = runtime
        .transport()
        .and_then(|t| t.lan_local_addr())
        .map(|addr| addr.to_string());
    let admin_socket = runtime
        .admin_endpoint()
        .and_then(|ep| ep.to_lock_socket_path().ok());

    if json_out {
        print_json(&json!({
            "started": true,
            "hostId": summary.id,
            "hostName": summary.name,
            "profileDir": runtime.profile_dir(),
            "protocolVersion": summary.protocol_version,
            "lanAddress": lan_addr,
            "adminSocket": admin_socket,
        }));
    } else {
        println!("Pigcode host started");
        println!("  Host Name:  {}", summary.name);
        println!("  Host ID:    {}", summary.id.0);
        println!("  Profile:    {}", runtime.profile_dir().display());
        if let Some(ref addr) = lan_addr {
            println!("  LAN WS:     ws://{addr}/ws");
        } else {
            println!("  LAN WS:     disabled");
        }
        if let Some(ref sock) = admin_socket {
            println!("  Admin Sock: {sock}");
        }
        println!("Press Ctrl+C or run `pigcode stop` to shut down gracefully.");
    }

    let final_reason = runtime.run_until_shutdown().await;
    if !json_out {
        println!("Pigcode host stopped ({final_reason:?}).");
    }
    ExitCode::SUCCESS
}

async fn cmd_status(profile_dir: PathBuf, json_out: bool) -> ExitCode {
    let client = match AdminSocketClient::for_profile_dir(&profile_dir) {
        Ok(c) => c,
        Err(err) => {
            emit_error(json_out, &format!("failed to resolve admin socket: {err}"));
            return ExitCode::FAILURE;
        }
    };

    match client.host_status().await {
        Ok(status) => {
            if json_out {
                print_json(&json!({
                    "running": true,
                    "hostId": status.host_id,
                    "hostName": status.host_name,
                    "runtime": status.runtime,
                    "protocolVersion": status.protocol_version,
                    "activeRuns": status.active_runs,
                    "pendingRequests": status.pending_requests,
                    "profileDir": profile_dir,
                }));
            } else {
                println!("Status:           running");
                println!("Host Name:        {}", status.host_name);
                println!("Host ID:          {}", status.host_id.0);
                println!("Runtime:          {}", status.runtime);
                println!("Protocol Version: {}", status.protocol_version);
                println!("Active Runs:      {}", status.active_runs);
                println!("Pending Requests: {}", status.pending_requests);
                println!("Profile Dir:      {}", profile_dir.display());
            }
            ExitCode::SUCCESS
        }
        Err(err) if is_offline_error(&err) => {
            if json_out {
                print_json(&json!({
                    "running": false,
                    "profileDir": profile_dir,
                    "error": err.to_string(),
                }));
            } else {
                eprintln!(
                    "Pigcode host is not running (profile: {}).",
                    profile_dir.display()
                );
            }
            ExitCode::FAILURE
        }
        Err(err) => {
            emit_error(json_out, &format!("failed to query host status: {err}"));
            ExitCode::FAILURE
        }
    }
}

async fn cmd_name(profile_dir: PathBuf, display_name: Option<String>, json_out: bool) -> ExitCode {
    let client = match AdminSocketClient::for_profile_dir(&profile_dir) {
        Ok(c) => c,
        Err(err) => {
            emit_error(json_out, &format!("failed to resolve admin socket: {err}"));
            return ExitCode::FAILURE;
        }
    };

    match display_name {
        Some(new_name) => {
            let trimmed = new_name.trim().to_owned();
            if trimmed.is_empty() {
                emit_error(json_out, "host display name must not be empty");
                return ExitCode::FAILURE;
            }
            match client
                .host_set_name(&HostSetNameParams { host_name: trimmed })
                .await
            {
                Ok(result) => {
                    if json_out {
                        print_json(&result);
                    } else {
                        println!("Host name updated: {}", result.host_name);
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    emit_admin_client_error(json_out, "host.setName", &profile_dir, &err);
                    ExitCode::FAILURE
                }
            }
        }
        None => match client.host_status().await {
            Ok(status) => {
                if json_out {
                    print_json(&json!({ "hostName": status.host_name }));
                } else {
                    println!("{}", status.host_name);
                }
                ExitCode::SUCCESS
            }
            Err(err) => {
                emit_admin_client_error(json_out, "host.status", &profile_dir, &err);
                ExitCode::FAILURE
            }
        },
    }
}

async fn cmd_relay(profile_dir: PathBuf, action: RelayAction, json_out: bool) -> ExitCode {
    let client = match AdminSocketClient::for_profile_dir(&profile_dir) {
        Ok(c) => c,
        Err(err) => {
            emit_error(json_out, &format!("failed to resolve admin socket: {err}"));
            return ExitCode::FAILURE;
        }
    };

    match action {
        RelayAction::View => match client.relay_view().await {
            Ok(view) => {
                if json_out {
                    print_json(&view);
                } else if view.configured {
                    println!("Configured: true");
                    println!("Connected:  {}", view.connected);
                    if let Some(url) = view.relay_url {
                        println!("Relay URL:  {url}");
                    }
                    if let Some(rev) = view.relay_revision {
                        println!("Revision:   {rev}");
                    }
                } else {
                    println!("Relay is not configured.");
                }
                ExitCode::SUCCESS
            }
            Err(err) => {
                emit_admin_client_error(json_out, "relay.view", &profile_dir, &err);
                ExitCode::FAILURE
            }
        },
        RelayAction::Set {
            url,
            token,
            token_stdin,
        } => {
            let resolved_token = match resolve_relay_token(token, token_stdin) {
                Ok(tok) => tok,
                Err(msg) => {
                    emit_error(json_out, &msg);
                    return ExitCode::FAILURE;
                }
            };
            let params = RelayTestAndSaveParams {
                relay_url: url,
                relay_token: resolved_token,
            };
            match client.relay_test_and_save(&params).await {
                Ok(result) => {
                    if json_out {
                        print_json(&result);
                    } else {
                        println!("Relay verified and saved:");
                        println!("  URL:      {}", result.relay_url);
                        println!("  Revision: {}", result.relay_revision);
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    emit_admin_client_error(json_out, "relay.testAndSave", &profile_dir, &err);
                    ExitCode::FAILURE
                }
            }
        }
        RelayAction::Clear => match client.relay_clear().await {
            Ok(result) => {
                if json_out {
                    print_json(&result);
                } else if result.cleared {
                    println!("Relay configuration cleared.");
                } else {
                    println!("No Relay configuration was set.");
                }
                ExitCode::SUCCESS
            }
            Err(err) => {
                emit_admin_client_error(json_out, "relay.clear", &profile_dir, &err);
                ExitCode::FAILURE
            }
        },
    }
}

async fn cmd_pair(profile_dir: PathBuf, args: PairArgs, json_out: bool) -> ExitCode {
    let client = match AdminSocketClient::for_profile_dir(&profile_dir) {
        Ok(c) => c,
        Err(err) => {
            emit_error(json_out, &format!("failed to resolve admin socket: {err}"));
            return ExitCode::FAILURE;
        }
    };

    match args.action {
        None => cmd_pair_start(&client, &profile_dir, args.start, json_out).await,
        Some(PairAction::Start(flags)) => {
            cmd_pair_start(&client, &profile_dir, flags, json_out).await
        }
        Some(PairAction::View) => match client.pairing_view().await {
            Ok(view) => {
                if json_out {
                    print_json(&view);
                } else if !view.active {
                    println!("No active pairing session.");
                } else {
                    println!("Active pairing session:");
                    if let Some(sid) = view.session_id {
                        println!("  Session ID:        {sid}");
                    }
                    if let Some(role) = view.role {
                        println!("  Role:              {role:?}");
                    }
                    if let Some(stage) = view.stage {
                        println!("  Stage:             {stage:?}");
                    }
                    if let Some(name) = view.device_name {
                        println!("  Device Name:       {name}");
                    }
                    if let Some(code) = view.verification_code {
                        println!("  Verification Code: {code}");
                    }
                    if let Some(exp) = view.expires_at {
                        println!("  Expires At (ms):   {exp}");
                    }
                }
                ExitCode::SUCCESS
            }
            Err(err) => {
                emit_admin_client_error(json_out, "pairing.view", &profile_dir, &err);
                ExitCode::FAILURE
            }
        },
        Some(PairAction::Confirm {
            first,
            second,
            session_id,
        }) => {
            let (resolved_session_id, verification_code) = match second {
                Some(code) => (Some(first), code),
                None => (session_id, first),
            };
            let params = PairingConfirmParams {
                session_id: resolved_session_id,
                verification_code: verification_code.trim().to_owned(),
            };
            match client.pairing_confirm(&params).await {
                Ok(result) => {
                    if json_out {
                        print_json(&result);
                    } else if let Some(dev) = result.device {
                        println!(
                            "Device approved: {} ({:?}/{:?}, id: {})",
                            dev.name, dev.role, dev.platform, dev.device_id.0
                        );
                    } else {
                        println!("Pairing confirmed (approved={}).", result.approved);
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    emit_admin_client_error(json_out, "pairing.confirm", &profile_dir, &err);
                    ExitCode::FAILURE
                }
            }
        }
        Some(PairAction::Cancel { session_id }) => {
            match client
                .pairing_cancel(&PairingCancelParams { session_id })
                .await
            {
                Ok(result) => {
                    if json_out {
                        print_json(&result);
                    } else if result.cancelled {
                        println!("Pairing session cancelled.");
                    } else {
                        println!("No active pairing session to cancel.");
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    emit_admin_client_error(json_out, "pairing.cancel", &profile_dir, &err);
                    ExitCode::FAILURE
                }
            }
        }
    }
}

async fn cmd_pair_start(
    client: &AdminSocketClient,
    profile_dir: &Path,
    flags: PairStartFlags,
    json_out: bool,
) -> ExitCode {
    let role = flags.resolved_role();
    let started = match client
        .pairing_start(&PairingStartParams {
            role,
            ttl_seconds: flags.ttl,
        })
        .await
    {
        Ok(res) => res,
        Err(err) => {
            emit_admin_client_error(json_out, "pairing.start", profile_dir, &err);
            return ExitCode::FAILURE;
        }
    };

    if json_out {
        print_json(&started);
        return ExitCode::SUCCESS;
    }

    match started.role {
        DeviceRole::Mobile => {
            println!("Scan this QR code with the Pigcode Mobile app:");
            match render_qr_utf8(&started.payload_json) {
                Ok(qr) => println!("\n{qr}"),
                Err(err) => {
                    eprintln!("Warning: unable to render terminal QR code: {err}");
                    println!("{}", started.payload_json);
                }
            }
            if flags.show_raw {
                println!("Raw Payload:\n{}", started.payload_json);
            }
        }
        DeviceRole::Desktop => {
            println!("Paste this pairing link in Pigcode Desktop:");
            if let Some(ref uri) = started.pairing_uri {
                println!("\n  {uri}\n");
            }
            if flags.show_raw || started.pairing_uri.is_none() {
                println!("Raw Payload:\n{}", started.payload_json);
            }
        }
    }

    println!("Session ID: {}", started.session_id);

    if flags.no_wait || !io::stdin().is_terminal() {
        println!(
            "Run `pigcode pair view` to check status and `pigcode pair confirm {} <6-digit-code>` to approve.",
            started.session_id
        );
        return ExitCode::SUCCESS;
    }

    println!("Waiting for peer to connect (press Ctrl+C to cancel)...");
    let session_id = started.session_id;
    let mut ticker = tokio::time::interval(PAIR_POLL_INTERVAL);

    loop {
        tokio::select! {
            biased;
            ctrl = tokio::signal::ctrl_c() => {
                if let Err(err) = ctrl {
                    eprintln!("Failed to listen for Ctrl+C: {err}");
                }
                let _cancel = client
                    .pairing_cancel(&PairingCancelParams {
                        session_id: Some(session_id.clone()),
                    })
                    .await;
                eprintln!("\nPairing cancelled.");
                return ExitCode::FAILURE;
            }
            _ = ticker.tick() => {
                let view = match client.pairing_view().await {
                    Ok(v) => v,
                    Err(err) => {
                        emit_admin_client_error(false, "pairing.view", profile_dir, &err);
                        return ExitCode::FAILURE;
                    }
                };
                if !view.active || view.session_id.as_deref() != Some(session_id.as_str()) {
                    eprintln!("Pairing session expired or was closed.");
                    return ExitCode::FAILURE;
                }
                if view.stage == Some(HandshakeStage::Approval)
                    && let Some(code) = view.verification_code
                {
                    let peer_name = view.device_name.as_deref().unwrap_or("Unknown device");
                    println!("\nPeer connected:    {peer_name}");
                    println!("Verification Code: {code}");
                    let confirmed = prompt_pair_approval(&code);
                    if !confirmed {
                        let _cancel = client
                            .pairing_cancel(&PairingCancelParams {
                                session_id: Some(session_id.clone()),
                            })
                            .await;
                        println!("Pairing rejected and cancelled.");
                        return ExitCode::FAILURE;
                    }
                    match client
                        .pairing_confirm(&PairingConfirmParams {
                            session_id: Some(session_id),
                            verification_code: code,
                        })
                        .await
                    {
                        Ok(result) => {
                            if let Some(dev) = result.device {
                                println!(
                                    "Paired successfully: {} ({:?}/{:?}, id: {})",
                                    dev.name, dev.role, dev.platform, dev.device_id.0
                                );
                            } else {
                                println!("Paired successfully.");
                            }
                            return ExitCode::SUCCESS;
                        }
                        Err(err) => {
                            emit_admin_client_error(false, "pairing.confirm", profile_dir, &err);
                            return ExitCode::FAILURE;
                        }
                    }
                }
            }
        }
    }
}

async fn cmd_devices(profile_dir: PathBuf, json_out: bool) -> ExitCode {
    let client = match AdminSocketClient::for_profile_dir(&profile_dir) {
        Ok(c) => c,
        Err(err) => {
            emit_error(json_out, &format!("failed to resolve admin socket: {err}"));
            return ExitCode::FAILURE;
        }
    };

    match client.devices_list().await {
        Ok(list) => {
            if json_out {
                print_json(&list);
            } else if list.devices.is_empty() {
                println!("No paired devices.");
            } else {
                for dev in list.devices {
                    let status = if dev.online { "online" } else { "offline" };
                    println!(
                        "{}  {:20}  {:?}/{:?}  [{}]  paired={}",
                        dev.device_id.0, dev.name, dev.role, dev.platform, status, dev.paired_at
                    );
                }
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            emit_admin_client_error(json_out, "devices.list", &profile_dir, &err);
            ExitCode::FAILURE
        }
    }
}

async fn cmd_revoke(profile_dir: PathBuf, device_id: String, json_out: bool) -> ExitCode {
    let trimmed = device_id.trim().to_owned();
    if trimmed.is_empty() {
        emit_error(json_out, "device ID must not be empty");
        return ExitCode::FAILURE;
    }

    let client = match AdminSocketClient::for_profile_dir(&profile_dir) {
        Ok(c) => c,
        Err(err) => {
            emit_error(json_out, &format!("failed to resolve admin socket: {err}"));
            return ExitCode::FAILURE;
        }
    };

    match client
        .devices_revoke(&DevicesRevokeParams {
            device_id: DeviceId(trimmed.clone()),
        })
        .await
    {
        Ok(result) => {
            if json_out {
                print_json(&result);
            } else if result.revoked {
                println!("Revoked device {trimmed}.");
            } else {
                println!("Device {trimmed} was not found.");
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            emit_admin_client_error(json_out, "devices.revoke", &profile_dir, &err);
            ExitCode::FAILURE
        }
    }
}

async fn cmd_stop(
    profile_dir: PathBuf,
    reason: RelayHostLifecycleState,
    json_out: bool,
) -> ExitCode {
    let client = match AdminSocketClient::for_profile_dir(&profile_dir) {
        Ok(c) => c,
        Err(err) => {
            emit_error(json_out, &format!("failed to resolve admin socket: {err}"));
            return ExitCode::FAILURE;
        }
    };

    match client
        .host_stop(&HostStopParams {
            reason: Some(reason),
        })
        .await
    {
        Ok(result) => {
            if json_out {
                print_json(&result);
            } else {
                println!("Host stop requested (reason: {reason:?}).");
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            emit_admin_client_error(json_out, "host.stop", &profile_dir, &err);
            ExitCode::FAILURE
        }
    }
}

fn render_qr_utf8(payload: &str) -> Result<String, String> {
    let code = QrCode::new(payload.as_bytes()).map_err(|err| err.to_string())?;
    Ok(code
        .render::<unicode::Dense1x2>()
        .dark_color(unicode::Dense1x2::Light)
        .light_color(unicode::Dense1x2::Dark)
        .quiet_zone(true)
        .build())
}

fn resolve_relay_token(token_arg: Option<String>, token_stdin: bool) -> Result<String, String> {
    if !token_stdin
        && let Some(raw) = token_arg
        && !raw.trim().is_empty()
    {
        return Ok(raw.trim().to_owned());
    }

    if token_stdin || !io::stdin().is_terminal() {
        let mut buf = String::new();
        io::stdin()
            .read_to_string(&mut buf)
            .map_err(|err| format!("failed to read relay token from stdin: {err}"))?;
        let trimmed = buf.trim().to_owned();
        if trimmed.is_empty() {
            return Err("relay token read from stdin was empty".to_owned());
        }
        return Ok(trimmed);
    }

    let mut stderr = io::stderr();
    write!(stderr, "Enter relay token: ")
        .and_then(|()| stderr.flush())
        .map_err(|err| format!("failed to write relay token prompt: {err}"))?;
    let mut line = String::new();
    io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|err| format!("failed to read relay token from stdin: {err}"))?;
    let trimmed = line.trim().to_owned();
    if trimmed.is_empty() {
        return Err(
            "relay token is required (pass --token, PIGCODE_RELAY_TOKEN, or --token-stdin)"
                .to_owned(),
        );
    }
    Ok(trimmed)
}

fn prompt_pair_approval(expected_code: &str) -> bool {
    let mut stdout = io::stdout();
    if write!(
        stdout,
        "Verify the 6-digit code matches on the device. Approve? [y/N]: "
    )
    .and_then(|()| stdout.flush())
    .is_err()
    {
        return false;
    }
    let mut line = String::new();
    if io::stdin().lock().read_line(&mut line).is_err() {
        return false;
    }
    let answer = line.trim();
    answer.eq_ignore_ascii_case("y")
        || answer.eq_ignore_ascii_case("yes")
        || answer == expected_code
}

fn is_offline_error(err: &AdminClientError) -> bool {
    matches!(
        err,
        AdminClientError::Connect { .. } | AdminClientError::Timeout { .. }
    )
}

fn emit_admin_client_error(
    json_out: bool,
    method: &str,
    profile_dir: &Path,
    err: &AdminClientError,
) {
    if is_offline_error(err) {
        emit_error(
            json_out,
            &format!(
                "Pigcode host is not running for profile `{}` ({method} failed: {err})",
                profile_dir.display()
            ),
        );
    } else {
        emit_error(json_out, &format!("{method} failed: {err}"));
    }
}

fn print_json<T: Serialize>(value: &T) {
    match serde_json::to_string_pretty(value) {
        Ok(encoded) => println!("{encoded}"),
        Err(err) => {
            println!("{{\"error\":\"failed to serialize JSON output: {err}\"}}");
        }
    }
}

fn emit_error(json_out: bool, message: &str) {
    if json_out {
        print_json(&json!({ "ok": false, "error": message }));
    } else {
        eprintln!("Error: {message}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_cli_subcommands_and_global_flags() {
        let parsed = Cli::try_parse_from([
            "pigcode",
            "--profile-dir",
            "/tmp/pigcode-test",
            "--json",
            "start",
            "--name",
            "NAS Host",
            "--lan-port",
            "off",
            "--no-shell-env",
        ])
        .expect("parse start");
        assert_eq!(parsed.profile_dir, Some(PathBuf::from("/tmp/pigcode-test")));
        assert!(parsed.json);
        match parsed.command {
            Command::Start(args) => {
                assert_eq!(args.name.as_deref(), Some("NAS Host"));
                assert_eq!(args.lan_port, Some(LanPortArg::Off));
                assert!(args.no_shell_env);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let status = Cli::try_parse_from(["pigcode", "status", "--json"]).expect("parse status");
        assert!(status.json);
        assert!(matches!(status.command, Command::Status));

        let name = Cli::try_parse_from(["pigcode", "name", "Office Mac"]).expect("parse name");
        assert!(matches!(
            name.command,
            Command::Name {
                display_name: Some(ref n)
            } if n == "Office Mac"
        ));

        let relay_view =
            Cli::try_parse_from(["pigcode", "relay", "status"]).expect("parse relay status alias");
        assert!(matches!(
            relay_view.command,
            Command::Relay {
                action: RelayAction::View
            }
        ));

        let relay_set = Cli::try_parse_from([
            "pigcode",
            "relay",
            "set",
            "wss://relay.example.com/ws/v1/connect",
            "--token",
            "secret-tok",
        ])
        .expect("parse relay set");
        assert!(matches!(
            relay_set.command,
            Command::Relay {
                action: RelayAction::Set { .. }
            }
        ));

        let relay_clear =
            Cli::try_parse_from(["pigcode", "relay", "clear"]).expect("parse relay clear");
        assert!(matches!(
            relay_clear.command,
            Command::Relay {
                action: RelayAction::Clear
            }
        ));

        let pair_desktop =
            Cli::try_parse_from(["pigcode", "pair", "--role", "desktop", "--no-wait"])
                .expect("parse pair desktop");
        match pair_desktop.command {
            Command::Pair(args) => {
                assert!(args.action.is_none());
                assert_eq!(args.start.resolved_role(), DeviceRole::Desktop);
                assert!(args.start.no_wait);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let pair_confirm = Cli::try_parse_from(["pigcode", "pair", "confirm", "sess_1", "123456"])
            .expect("parse pair confirm");
        match pair_confirm.command {
            Command::Pair(PairArgs {
                action:
                    Some(PairAction::Confirm {
                        first,
                        second,
                        session_id,
                    }),
                ..
            }) => {
                assert_eq!(first, "sess_1");
                assert_eq!(second.as_deref(), Some("123456"));
                assert!(session_id.is_none());
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let pair_cancel =
            Cli::try_parse_from(["pigcode", "pair", "cancel"]).expect("parse pair cancel");
        assert!(matches!(
            pair_cancel.command,
            Command::Pair(PairArgs {
                action: Some(PairAction::Cancel { .. }),
                ..
            })
        ));

        let pair_view = Cli::try_parse_from(["pigcode", "pair", "view"]).expect("parse pair view");
        assert!(matches!(
            pair_view.command,
            Command::Pair(PairArgs {
                action: Some(PairAction::View),
                ..
            })
        ));

        let devices = Cli::try_parse_from(["pigcode", "devices"]).expect("parse devices");
        assert!(matches!(devices.command, Command::Devices));

        let revoke =
            Cli::try_parse_from(["pigcode", "revoke", "abc123", "--yes"]).expect("parse revoke");
        assert!(matches!(
            revoke.command,
            Command::Revoke {
                ref device_id,
                yes: true
            } if device_id == "abc123"
        ));

        let stop =
            Cli::try_parse_from(["pigcode", "stop", "--reason", "restarting"]).expect("parse stop");
        assert!(matches!(
            stop.command,
            Command::Stop {
                reason: CliStopReason::Restarting
            }
        ));
    }

    #[test]
    fn lan_port_arg_parses_numbers_and_off() {
        assert_eq!(LanPortArg::from_str("39871"), Ok(LanPortArg::Port(39871)));
        assert_eq!(LanPortArg::from_str("0"), Ok(LanPortArg::Port(0)));
        assert_eq!(LanPortArg::from_str("off"), Ok(LanPortArg::Off));
        assert_eq!(LanPortArg::from_str("OFF"), Ok(LanPortArg::Off));
        assert!(LanPortArg::from_str("not-a-port").is_err());
    }

    #[test]
    fn renders_utf8_qr_code_for_mobile_pairing_payload() {
        let sample = r#"{"type":"pigcode.mobilePair","version":1,"relayUrl":"wss://relay.example.com/ws/v1/connect","relayToken":"tok","hostKey":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","hostName":"Test","secret":"BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB","expiresAt":1796023000000}"#;
        let qr = render_qr_utf8(sample).expect("render QR");
        assert!(!qr.is_empty());
        assert!(qr.lines().count() > 10);
    }
}

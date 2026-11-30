//! CLI exporting Pigcode v1 Draft 2020-12 JSON Schema and zero-dependency pure Dart 3 models,
//! with `--check` byte-for-byte drift detection for CI.

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use pigcode_protocol::schema::{
    check_workspace, default_workspace_root, export_to_workspace, schema_protocol_version,
};

struct CliOptions {
    check: bool,
    root: PathBuf,
    show_help: bool,
}

fn parse_args() -> Result<CliOptions, String> {
    let mut check = false;
    let mut root: Option<PathBuf> = None;
    let mut show_help = false;

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--check" => check = true,
            "--root" => {
                let value = args
                    .next()
                    .ok_or_else(|| "missing directory path after --root".to_owned())?;
                root = Some(PathBuf::from(value));
            }
            "-h" | "--help" => show_help = true,
            other => {
                return Err(format!("unrecognized argument: {other}"));
            }
        }
    }

    Ok(CliOptions {
        check,
        root: root.unwrap_or_else(default_workspace_root),
        show_help,
    })
}

fn print_usage() {
    println!(
        "Usage: export_schema [--check] [--root <DIR>]\n\
         \n\
         Exports Pigcode protocol v{} Draft 2020-12 JSON Schema and pure Dart 3 models.\n\
         \n\
         Options:\n\
         \x20 --check         Verify disk snapshots match generated outputs byte-for-byte\n\
         \x20 --root <DIR>    Override target pigcode/ workspace root directory\n\
         \x20 -h, --help      Show this help message",
        schema_protocol_version()
    );
}

fn main() -> ExitCode {
    let opts = match parse_args() {
        Ok(opts) => opts,
        Err(err) => {
            eprintln!("error: {err}");
            eprintln!("Run with --help for usage.");
            return ExitCode::from(2);
        }
    };

    if opts.show_help {
        print_usage();
        return ExitCode::SUCCESS;
    }

    if opts.check {
        match check_workspace(&opts.root) {
            Ok(report) if report.is_clean() => {
                println!(
                    "export_schema: protocol v{} schema and Dart 3 models are up to date.",
                    schema_protocol_version()
                );
                ExitCode::SUCCESS
            }
            Ok(report) => {
                eprintln!(
                    "export_schema: drift detected for protocol v{}:",
                    schema_protocol_version()
                );
                for path in &report.missing {
                    eprintln!("  missing:    {path}");
                }
                for path in &report.modified {
                    eprintln!("  modified:   {path}");
                }
                for path in &report.unexpected {
                    eprintln!("  unexpected: {path}");
                }
                eprintln!("Run `cargo run -p pigcode-protocol --bin export_schema` to regenerate.");
                ExitCode::FAILURE
            }
            Err(err) => {
                eprintln!("export_schema: check failed: {err}");
                ExitCode::FAILURE
            }
        }
    } else {
        match export_to_workspace(&opts.root) {
            Ok(written) => {
                println!(
                    "export_schema: wrote {} protocol v{} artifacts under {}:",
                    written.len(),
                    schema_protocol_version(),
                    opts.root.display()
                );
                for path in written {
                    println!("  {path}");
                }
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("export_schema: export failed: {err}");
                ExitCode::FAILURE
            }
        }
    }
}

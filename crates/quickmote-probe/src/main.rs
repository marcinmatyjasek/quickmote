//! CLI entry point for `quickmote-probe`.

use std::env;
use std::process::ExitCode;

use quickmote_probe::sanitize::{format_json, format_text};
use quickmote_probe::{
    help_text, parse_args, run_live_probe, version_text, CliAction, OutputFormat,
};

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match parse_args(&args) {
        Ok(CliAction::Help) => {
            print!("{}", help_text());
            ExitCode::SUCCESS
        }
        Ok(CliAction::Version) => {
            println!("{}", version_text());
            ExitCode::SUCCESS
        }
        Ok(CliAction::Run(format)) => {
            let report = run_live_probe();
            let rendered = match format {
                OutputFormat::Text => format_text(&report),
                OutputFormat::Json => format_json(&report),
            };
            print!("{rendered}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::from(2)
        }
    }
}

//! CLI entry point for `quickmote-m1-bench`.

use std::env;
use std::process::ExitCode;

use quickmote_m1_bench::cli::{
    execute_run, execute_verify_ubuntu, help_text, parse_args, version_text, CliCommand,
    OutputFormat,
};
use quickmote_m1_bench::format::{
    render_pipeline_json, render_pipeline_text, render_ubuntu_verify_json,
    render_ubuntu_verify_text,
};
use quickmote_m1_bench::verify::UbuntuVerifyStatus;
use quickmote_probe::sanitize::sanitize_text;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match parse_args(&args) {
        Ok(CliCommand::Help) => {
            print!("{}", help_text());
            ExitCode::SUCCESS
        }
        Ok(CliCommand::Version) => {
            println!("{}", version_text());
            ExitCode::SUCCESS
        }
        Ok(CliCommand::Run(opts)) => match execute_run(&opts) {
            Ok(report) => {
                let rendered = match opts.output_format {
                    OutputFormat::Text => render_pipeline_text(&report),
                    OutputFormat::Json => render_pipeline_json(&report),
                };
                print!("{rendered}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: {}", sanitize_text(&err.to_string()));
                ExitCode::FAILURE
            }
        },
        Ok(CliCommand::VerifyUbuntu(opts)) => {
            let report = execute_verify_ubuntu(&opts);
            let rendered = match opts.output_format {
                OutputFormat::Text => render_ubuntu_verify_text(&report),
                OutputFormat::Json => render_ubuntu_verify_json(&report),
            };
            print!("{rendered}");
            if report.status == UbuntuVerifyStatus::Fail {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(message) => {
            eprintln!("error: {}", sanitize_text(&message));
            ExitCode::from(2)
        }
    }
}

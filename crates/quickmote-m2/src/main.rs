//! CLI binary entrypoint for `quickmote-m2`.

use std::env;
use std::process::ExitCode;

use quickmote_m2::cli::{help_text, parse_args, version_text, CliAction, OutputFormat};
use quickmote_m2::format::{
    format_click_latency_report, render_host_report_json, render_host_report_text,
    render_m2_report_json, render_m2_report_text,
};
use quickmote_m2::m4_bench::{format_m4_matrix_report, run_compare_rustdesk, run_m4_matrix_bench};
use quickmote_m2::m5_verify::{format_m5_verify_report, run_verify_macos};
use quickmote_m2::runner::{
    run_click_latency_bench, run_client_cli, run_host_cli, run_loopback_bench,
};
use quickmote_probe::sanitize::sanitize_text;
use tokio::sync::watch;

fn spawn_ctrl_c_watcher() -> watch::Receiver<bool> {
    let (tx, rx) = watch::channel(false);
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = tx.send(true);
        }
    });
    rx
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let action = match parse_args(&args) {
        Ok(action) => action,
        Err(err) => {
            eprintln!("error: {}", sanitize_text(&err.to_string()));
            return ExitCode::from(2);
        }
    };

    match action {
        CliAction::Help => {
            print!("{}", help_text());
            ExitCode::SUCCESS
        }
        CliAction::Version => {
            println!("{}", version_text());
            ExitCode::SUCCESS
        }
        CliAction::Host(config) => {
            let shutdown = spawn_ctrl_c_watcher();
            match run_host_cli(&config, Some(shutdown)).await {
                Ok(report) => {
                    let rendered = match config.output_format {
                        OutputFormat::Text => render_host_report_text(&report),
                        OutputFormat::Json => render_host_report_json(&report),
                    };
                    print!("{rendered}");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {}", sanitize_text(&err.to_string()));
                    ExitCode::FAILURE
                }
            }
        }
        CliAction::Client(config) => {
            let shutdown = spawn_ctrl_c_watcher();
            match run_client_cli(&config, Some(shutdown)).await {
                Ok(report) => {
                    let rendered = match config.output_format {
                        OutputFormat::Text => render_m2_report_text(&report),
                        OutputFormat::Json => render_m2_report_json(&report),
                    };
                    print!("{rendered}");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {}", sanitize_text(&err.to_string()));
                    ExitCode::FAILURE
                }
            }
        }
        CliAction::LoopbackBench(config) => match run_loopback_bench(&config).await {
            Ok(report) => {
                let rendered = match config.output_format {
                    OutputFormat::Text => render_m2_report_text(&report),
                    OutputFormat::Json => render_m2_report_json(&report),
                };
                print!("{rendered}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: {}", sanitize_text(&err.to_string()));
                ExitCode::FAILURE
            }
        },
        CliAction::ClickLatencyBench(config) => match run_click_latency_bench(&config).await {
            Ok(report) => {
                let rendered = format_click_latency_report(&report, config.output_format);
                print!("{rendered}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: {}", sanitize_text(&err.to_string()));
                ExitCode::FAILURE
            }
        },
        CliAction::M4MatrixBench(config) => match run_m4_matrix_bench(&config).await {
            Ok(report) => {
                let rendered = format_m4_matrix_report(&report, config.output_format);
                print!("{rendered}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: {}", sanitize_text(&err.to_string()));
                ExitCode::FAILURE
            }
        },
        CliAction::CompareRustDesk(config) => match run_compare_rustdesk(&config) {
            Ok(rendered) => {
                print!("{rendered}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: {}", sanitize_text(&err.to_string()));
                ExitCode::FAILURE
            }
        },
        CliAction::VerifyMacOs(config) => match run_verify_macos(&config).await {
            Ok(report) => {
                let rendered = format_m5_verify_report(&report, config.output_format);
                print!("{rendered}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: {}", sanitize_text(&err.to_string()));
                ExitCode::FAILURE
            }
        },
    }
}

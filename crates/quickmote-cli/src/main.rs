//! CLI binary entrypoint for `quickmote-cli`.

use std::env;
use std::process::ExitCode;
use std::time::Duration;

use quickmote_cli::apps_cli::{run_access_cli, run_apps_cli_async};
use quickmote_cli::cli::{help_text, parse_args, version_text, CliAction, OutputFormat};
use quickmote_cli::format::{
    format_click_latency_report, render_host_report_json, render_host_report_text,
    render_m2_report_json, render_m2_report_text,
};
use quickmote_cli::m4_bench::{format_m4_matrix_report, run_compare_rustdesk, run_m4_matrix_bench};
use quickmote_cli::m5_verify::{format_m5_verify_report, run_verify_macos};
use quickmote_cli::m6_mvp::{
    format_m6_verify_report, run_connect_cli, run_devices_cli, run_diagnostics_cli,
    run_disconnect_cli, run_pair_cli_async, run_status_cli, run_verify_mvp, run_wake_cli,
};
use quickmote_cli::runner::{
    run_click_latency_bench, run_client_cli, run_host_cli, run_loopback_bench,
};
use quickmote_probe::sanitize::sanitize_text;
use tokio::sync::watch;

const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);
#[cfg(unix)]
const PARENT_PID_ENV: &str = "QUICKMOTE_PARENT_PID";
#[cfg(unix)]
const PARENT_WATCHDOG_INTERVAL: Duration = Duration::from_millis(500);

#[cfg(any(unix, test))]
fn parse_expected_parent_pid(raw: Option<&str>) -> Option<u32> {
    raw.and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|&pid| pid > 1)
}

#[cfg(any(unix, test))]
const fn parent_watchdog_triggered(expected_ppid: u32, actual_ppid: u32) -> bool {
    expected_ppid > 1 && actual_ppid != expected_ppid
}

fn spawn_shutdown_watcher() -> watch::Receiver<bool> {
    let (tx, rx) = watch::channel(false);

    #[cfg(unix)]
    let mut sigterm = {
        use tokio::signal::unix::{signal, SignalKind};
        // Register SIGTERM handler synchronously before spawning so early termination signals
        // never bypass graceful shutdown.
        signal(SignalKind::terminate()).ok()
    };

    let sig_tx = tx.clone();
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            tokio::select! {
                res = tokio::signal::ctrl_c() => {
                    if res.is_ok() {
                        let _ = sig_tx.send(true);
                    }
                }
                () = async {
                    match sigterm.as_mut() {
                        Some(term) => {
                            if term.recv().await.is_some() {
                                let _ = sig_tx.send(true);
                            }
                        }
                        None => std::future::pending::<()>().await,
                    }
                } => {}
                () = sig_tx.closed() => {}
            }
        }
        #[cfg(not(unix))]
        {
            tokio::select! {
                res = tokio::signal::ctrl_c() => {
                    if res.is_ok() {
                        let _ = sig_tx.send(true);
                    }
                }
                () = sig_tx.closed() => {}
            }
        }
    });

    #[cfg(unix)]
    if let Some(expected_ppid) = parse_expected_parent_pid(env::var(PARENT_PID_ENV).ok().as_deref())
    {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(PARENT_WATCHDOG_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    () = tx.closed() => break,
                    _ = interval.tick() => {
                        let actual_ppid = std::os::unix::process::parent_id();
                        if parent_watchdog_triggered(expected_ppid, actual_ppid) {
                            eprintln!(
                                "Parent process changed (expected_ppid={expected_ppid}, actual_ppid={actual_ppid}); initiating graceful shutdown."
                            );
                            let _ = tx.send(true);
                            break;
                        }
                    }
                }
            }
        });
    }

    rx
}

fn main() -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!(
                "error: {}",
                sanitize_text(&format!("failed to start async runtime: {err}"))
            );
            return ExitCode::FAILURE;
        }
    };
    let exit_code = runtime.block_on(async_main());
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
    exit_code
}

async fn async_main() -> ExitCode {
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
            let shutdown = spawn_shutdown_watcher();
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
            let shutdown = spawn_shutdown_watcher();
            match run_client_cli(&config, Some(shutdown)).await {
                Ok(report) => {
                    if config.render != quickmote_cli::cli::RenderSinkChoice::StdioPipe {
                        let rendered = match config.output_format {
                            OutputFormat::Text => render_m2_report_text(&report),
                            OutputFormat::Json => render_m2_report_json(&report),
                        };
                        print!("{rendered}");
                    }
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
        CliAction::Devices(config) => match run_devices_cli(&config) {
            Ok(rendered) => {
                print!("{rendered}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: {}", sanitize_text(&err.to_string()));
                ExitCode::FAILURE
            }
        },
        CliAction::Pair(config) => match run_pair_cli_async(&config).await {
            Ok(rendered) => {
                print!("{rendered}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: {}", sanitize_text(&err.to_string()));
                ExitCode::FAILURE
            }
        },
        CliAction::Connect(config) => {
            let shutdown = spawn_shutdown_watcher();
            match run_connect_cli(&config, Some(shutdown)).await {
                Ok(report) => {
                    if config.render != quickmote_cli::cli::RenderSinkChoice::StdioPipe {
                        let rendered = match config.output_format {
                            OutputFormat::Text => render_m2_report_text(&report),
                            OutputFormat::Json => render_m2_report_json(&report),
                        };
                        print!("{rendered}");
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {}", sanitize_text(&err.to_string()));
                    ExitCode::FAILURE
                }
            }
        }
        CliAction::Status(config) => match run_status_cli(&config) {
            Ok(rendered) => {
                print!("{rendered}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: {}", sanitize_text(&err.to_string()));
                ExitCode::FAILURE
            }
        },
        CliAction::Disconnect(config) => match run_disconnect_cli(&config) {
            Ok(rendered) => {
                print!("{rendered}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: {}", sanitize_text(&err.to_string()));
                ExitCode::FAILURE
            }
        },
        CliAction::Diagnostics(config) => match run_diagnostics_cli(&config) {
            Ok(rendered) => {
                print!("{rendered}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: {}", sanitize_text(&err.to_string()));
                ExitCode::FAILURE
            }
        },
        CliAction::Wake(config) => match run_wake_cli(&config) {
            Ok(rendered) => {
                print!("{rendered}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: {}", sanitize_text(&err.to_string()));
                ExitCode::FAILURE
            }
        },
        CliAction::VerifyMvp(config) => match run_verify_mvp(&config).await {
            Ok(report) => {
                let rendered = format_m6_verify_report(&report, config.output_format);
                print!("{rendered}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: {}", sanitize_text(&err.to_string()));
                ExitCode::FAILURE
            }
        },
        CliAction::Apps(config) => {
            let shutdown = spawn_shutdown_watcher();
            match run_apps_cli_async(&config, Some(shutdown)).await {
                Ok(rendered) => {
                    print!("{rendered}");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {}", sanitize_text(&err.to_string()));
                    ExitCode::FAILURE
                }
            }
        }
        CliAction::Access(config) => match run_access_cli(&config) {
            Ok(rendered) => {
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

#[cfg(test)]
mod tests {
    use super::{parent_watchdog_triggered, parse_expected_parent_pid};

    #[test]
    fn parent_pid_mismatch_helper() {
        assert!(!parent_watchdog_triggered(4242, 4242));
        assert!(parent_watchdog_triggered(4242, 1));
        assert!(parent_watchdog_triggered(4242, 9999));
        assert!(parent_watchdog_triggered(4242, 0));

        // Disabled/invalid expected parent PIDs (0 or init/launchd PID 1) must never trigger.
        assert!(!parent_watchdog_triggered(0, 1));
        assert!(!parent_watchdog_triggered(1, 1));
        assert!(!parent_watchdog_triggered(1, 4242));

        assert_eq!(parse_expected_parent_pid(None), None);
        assert_eq!(parse_expected_parent_pid(Some("")), None);
        assert_eq!(parse_expected_parent_pid(Some("not-a-pid")), None);
        assert_eq!(parse_expected_parent_pid(Some("0")), None);
        assert_eq!(parse_expected_parent_pid(Some("1")), None);
        assert_eq!(parse_expected_parent_pid(Some(" 4242 ")), Some(4242));
    }
}

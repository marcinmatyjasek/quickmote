use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use quickmote_core::error::MvpError;
use quickmote_core::resources::{
    evaluate_performance_targets, evaluate_resource_targets, measure_current_process_rss_mb,
    measure_file_size_mb, parse_proc_status_rss_mb, parse_ps_rss_kib_to_mb, MvpPerformanceTargets,
    MvpResourceTargets, ObservedPerformance, ObservedResources, TargetCheckStatus,
};

#[test]
fn default_targets_match_requirements_md_thresholds() {
    let perf = MvpPerformanceTargets::default();
    assert_eq!(perf.target_width, 2560);
    assert_eq!(perf.target_height, 1440);
    assert!((perf.target_fps - 60.0).abs() < f64::EPSILON);
    assert!((perf.max_click_p50_ms - 30.0).abs() < f64::EPSILON);
    assert!((perf.max_click_p95_ms - 50.0).abs() < f64::EPSILON);
    assert!((perf.max_click_p99_ms - 80.0).abs() < f64::EPSILON);
    assert!((perf.max_time_to_usable_ms - 1000.0).abs() < f64::EPSILON);
    assert!((perf.max_dropped_frame_pct - 1.0).abs() < f64::EPSILON);

    let res = MvpResourceTargets::default();
    assert!((res.max_idle_ram_mb - 30.0).abs() < f64::EPSILON);
    assert!((res.max_idle_cpu_pct - 0.1).abs() < f64::EPSILON);
    assert!((res.max_main_window_ram_mb - 80.0).abs() < f64::EPSILON);
    assert!((res.max_session_1440p_ram_mb - 250.0).abs() < f64::EPSILON);
    assert!((res.max_session_1440p_cpu_pct - 10.0).abs() < f64::EPSILON);
    assert!((res.max_installed_size_mb - 50.0).abs() < f64::EPSILON);
    assert!((res.max_window_open_ms - 300.0).abs() < f64::EPSILON);
}

#[test]
fn performance_evaluation_handles_pass_fail_and_unverified_honestly() {
    let targets = MvpPerformanceTargets::default();

    // All metrics passing (including 5120x1440 ultrawide >= 2560x1440)
    let passing = ObservedPerformance {
        width: 5120,
        height: 1440,
        fps: Some(60.0),
        click_p50_ms: Some(18.5),
        click_p95_ms: Some(34.0),
        click_p99_ms: Some(55.2),
        time_to_usable_ms: Some(620.0),
        dropped_frame_pct: Some(0.25),
    };
    let evals = evaluate_performance_targets(&targets, &passing);
    assert_eq!(evals.len(), 7);
    assert!(evals.iter().all(|e| e.status == TargetCheckStatus::Pass));

    // Mix of pass, fail (strict `<` boundary at 30.0ms P50 and 1.0% dropped), and unverified
    let mixed = ObservedPerformance {
        width: 1920,
        height: 1080,
        fps: Some(59.9),
        click_p50_ms: Some(30.0),
        click_p95_ms: None,
        click_p99_ms: Some(79.9),
        time_to_usable_ms: None,
        dropped_frame_pct: Some(1.0),
    };
    let evals = evaluate_performance_targets(&targets, &mixed);
    assert_eq!(evals[0].status, TargetCheckStatus::Fail); // resolution 1920x1080 < 2560x1440
    assert_eq!(evals[1].status, TargetCheckStatus::Fail); // fps 59.9 < 60.0
    assert_eq!(evals[2].status, TargetCheckStatus::Fail); // p50 30.0 not < 30.0
    assert_eq!(evals[3].status, TargetCheckStatus::Unverified); // p95 missing
    assert_eq!(evals[4].status, TargetCheckStatus::Pass); // p99 79.9 < 80.0
    assert_eq!(evals[5].status, TargetCheckStatus::Unverified); // time_to_usable missing
    assert_eq!(evals[6].status, TargetCheckStatus::Fail); // dropped 1.0% not < 1.0%

    // Zero resolution is reported as Unverified rather than Pass
    let empty = ObservedPerformance::default();
    let empty_evals = evaluate_performance_targets(&targets, &empty);
    assert!(empty_evals
        .iter()
        .all(|e| e.status == TargetCheckStatus::Unverified));
}

#[test]
fn resource_evaluation_handles_pass_fail_and_unverified_honestly() {
    let targets = MvpResourceTargets::default();

    let passing = ObservedResources {
        idle_ram_mb: Some(14.2),
        idle_cpu_pct: Some(0.04),
        main_window_ram_mb: Some(48.0),
        session_1440p_ram_mb: Some(180.5),
        session_1440p_cpu_pct: Some(6.4),
        installed_size_mb: Some(22.1),
        window_open_ms: Some(140.0),
    };
    let evals = evaluate_resource_targets(&targets, &passing);
    assert_eq!(evals.len(), 7);
    assert!(evals.iter().all(|e| e.status == TargetCheckStatus::Pass));

    let mixed = ObservedResources {
        idle_ram_mb: Some(30.0),
        idle_cpu_pct: None,
        main_window_ram_mb: Some(85.0),
        session_1440p_ram_mb: Some(249.9),
        session_1440p_cpu_pct: Some(10.5),
        installed_size_mb: None,
        window_open_ms: Some(299.0),
    };
    let evals = evaluate_resource_targets(&targets, &mixed);
    assert_eq!(evals[0].status, TargetCheckStatus::Fail);
    assert_eq!(evals[1].status, TargetCheckStatus::Unverified);
    assert_eq!(evals[2].status, TargetCheckStatus::Fail);
    assert_eq!(evals[3].status, TargetCheckStatus::Pass);
    assert_eq!(evals[4].status, TargetCheckStatus::Fail);
    assert_eq!(evals[5].status, TargetCheckStatus::Unverified);
    assert_eq!(evals[6].status, TargetCheckStatus::Pass);
}

#[test]
fn proc_status_and_ps_rss_parsers_convert_kib_to_mib_accurately() {
    let linux_status = "\
Name:\tquickmote-host
State:\tS (sleeping)
VmPeak:\t   81920 kB
VmRSS:\t   24576 kB
Threads:\t4
";
    let parsed_linux = parse_proc_status_rss_mb(linux_status).expect("VmRSS should parse");
    assert!((parsed_linux - 24.0).abs() < 1e-9);
    assert_eq!(parse_proc_status_rss_mb("Name:\tno-rss\n"), None);
    assert_eq!(parse_proc_status_rss_mb("VmRSS:\tnot-a-number kB\n"), None);

    let parsed_macos = parse_ps_rss_kib_to_mb("   16384 \n").expect("ps rss should parse");
    assert!((parsed_macos - 16.0).abs() < 1e-9);
    assert_eq!(parse_ps_rss_kib_to_mb("   \n"), None);
    assert_eq!(parse_ps_rss_kib_to_mb("invalid"), None);
}

#[test]
fn live_rss_measurement_and_file_size_mb_work_on_current_host() {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let rss_mb =
            measure_current_process_rss_mb().expect("live RSS should succeed on macOS/Linux");
        assert!(rss_mb > 0.0 && rss_mb.is_finite());
    }

    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("quickmote_core_size_test_{unique}.bin"));
    let payload = vec![0u8; 512 * 1024]; // 0.5 MiB
    fs::write(&path, &payload).expect("write temp file");

    let size_mb = measure_file_size_mb(&path).expect("measure file size");
    assert!((size_mb - 0.5).abs() < 1e-9);

    let _ = fs::remove_file(&path);

    let missing_err = measure_file_size_mb(&path).expect_err("missing file must error");
    assert!(matches!(missing_err, MvpError::Storage(_)));

    let dir_err = measure_file_size_mb(&std::env::temp_dir())
        .expect_err("directory should be rejected as non-regular file");
    assert!(matches!(dir_err, MvpError::InvalidInput(_)));
}

#[test]
fn non_finite_and_negative_measurements_fail_explicitly() {
    let perf = ObservedPerformance {
        width: 2560,
        height: 1440,
        fps: Some(f64::NAN),
        click_p50_ms: Some(-1.0),
        click_p95_ms: Some(f64::INFINITY),
        click_p99_ms: Some(20.0),
        time_to_usable_ms: Some(200.0),
        dropped_frame_pct: Some(0.0),
    };
    let evals = evaluate_performance_targets(&MvpPerformanceTargets::default(), &perf);
    assert_eq!(evals[1].status, TargetCheckStatus::Fail);
    assert_eq!(evals[2].status, TargetCheckStatus::Fail);
    assert_eq!(evals[3].status, TargetCheckStatus::Fail);
    assert_eq!(evals[4].status, TargetCheckStatus::Pass);
}

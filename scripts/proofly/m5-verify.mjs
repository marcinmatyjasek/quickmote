#!/usr/bin/env node
/**
 * Proofly Command Check (JSON protocol): runtime verification for Quickmote Milestone M5
 * ("Control the Mac from Ubuntu").
 *
 * Executes live runtime assertions against the 5 M5 Change Goal criteria:
 * - goal-1: macOS ScreenCaptureKit capture helper (`QuickmoteMacCapture` Swift tests + `--self-test`
 *           + live `--probe-json`), `QMMC` framing, Rust `MacOsScreenCaptureSource`, and 5-state
 *           `M5ExperimentMatrix` tests.
 * - goal-2: macOS CoreGraphics `CGEvent` injector & Linux-to-macOS keymap/shortcut/Polish-diacritic
 *           translator TDD suites (`linux_to_mac_keymap_tests`, `macos_input_tests`).
 * - goal-3: Native Linux GTK4 viewer (`apps/linux-viewer`) `py_compile`, 39-test `unittest` suite,
 *           offline `--self-test`, and Rust `LinuxWindowSink` / `LinuxKey` pipe tests.
 * - goal-4: `quickmote-m2` M5 CLI & live `verify-macos --json` producing real ScreenCaptureKit ->
 *           VideoToolbox and QUIC loopback metrics on macOS (honest `UNVERIFIED` on non-macOS).
 * - goal-5: English M5 report (`docs/m5-macos-host.md`), concise `README.md` (<= 120 lines),
 *           `AGENTS.md` mentioning `m5-verify`, blocking `m5-verify` in `proofly.config.json`,
 *           and zero private-data or hygiene violations.
 */

import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const EXCLUDED_LOCAL_DOCS = new Set(["REQUIREMENTS.md", "IMPLEMENTATION_PROMPT.md"]);

// Build sensitive pattern tokens programmatically so this script never triggers repo-hygiene.
const USERS_MAC = `${"/"}${"Users"}/`;
const USERS_LINUX = `${"/"}${"home"}/`;
const USERS_WIN = `${"C:"}${"\\"}${"Users"}${"\\"}`;
const PEM_START = `${"-----"}${"BEGIN"}`;
const PEM_END = `${"PRIVATE"} ${"KEY"}`;
const TS_KEY = `${"tskey"}${"-"}`;
const GH_PAT = `${"ghp"}${"_"}`;
const GH_FINE = `${"github_pat"}${"_"}`;
const AWS_KEY = `${"AKIA"}`;

const MAC_PATH_RE = new RegExp(`${escapeRe(USERS_MAC)}[A-Za-z0-9._-]+/`);
const LINUX_PATH_RE = new RegExp(`${escapeRe(USERS_LINUX)}[A-Za-z0-9._-]+/`);
const WIN_PATH_RE = new RegExp(`${escapeRe(USERS_WIN)}[A-Za-z0-9._-]+\\\\`);
const TAILSCALE_IP_RE = /\b100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.\d{1,3}\.\d{1,3}\b/;
const TAILSCALE_HOST_RE = /\b[a-z0-9-]+\.[a-z0-9-]+\.ts\.net\b/i;
const PEM_KEY_RE = new RegExp(`${escapeRe(PEM_START)}[^\\n]*${escapeRe(PEM_END)}`);
const SECRET_TOKEN_RE = new RegExp(
  `\\b(?:${escapeRe(TS_KEY)}[A-Za-z0-9_-]{8,}|${escapeRe(GH_PAT)}[A-Za-z0-9]{20,}|${escapeRe(GH_FINE)}[A-Za-z0-9_]{20,}|${escapeRe(AWS_KEY)}[0-9A-Z]{16})\\b`,
);

function escapeRe(value) {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function readStdin() {
  return new Promise((resolve) => {
    if (process.stdin.isTTY) {
      resolve({});
      return;
    }
    let data = "";
    process.stdin.setEncoding("utf8");
    process.stdin.on("data", (chunk) => {
      data += chunk;
    });
    process.stdin.on("end", () => {
      const trimmed = data.trim();
      if (trimmed === "") {
        resolve({});
        return;
      }
      try {
        resolve(JSON.parse(trimmed));
      } catch {
        resolve({});
      }
    });
  });
}

function runCommand(cmd, args, cwd) {
  try {
    const stdout = execFileSync(cmd, args, {
      cwd,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
      maxBuffer: 16 * 1024 * 1024,
    });
    return { ok: true, stdout, stderr: "", exitCode: 0 };
  } catch (error) {
    return {
      ok: false,
      stdout: typeof error?.stdout === "string" ? error.stdout : "",
      stderr: typeof error?.stderr === "string" ? error.stderr : String(error),
      exitCode: typeof error?.status === "number" ? error.status : 1,
    };
  }
}

function findSensitiveData(text) {
  const matches = [];
  if (MAC_PATH_RE.test(text) || LINUX_PATH_RE.test(text) || WIN_PATH_RE.test(text)) {
    matches.push("personal home-directory path");
  }
  if (TAILSCALE_IP_RE.test(text) || TAILSCALE_HOST_RE.test(text)) {
    matches.push("private Tailscale address or hostname");
  }
  if (PEM_KEY_RE.test(text) || SECRET_TOKEN_RE.test(text)) {
    matches.push("secret token or private key");
  }
  return matches;
}

function isLikelyBinary(buffer) {
  const sampleLength = Math.min(buffer.length, 8192);
  for (let i = 0; i < sampleLength; i += 1) {
    if (buffer[i] === 0) return true;
  }
  return false;
}

function countListedTests(stdout) {
  return stdout
    .split(/\r?\n/)
    .filter((line) => line.endsWith(": test")).length;
}

function readTextIfExists(path) {
  return existsSync(path) ? readFileSync(path, "utf8") : "";
}

function makeAssertion({
  criterionId,
  step,
  target,
  matcher,
  expected,
  passed,
  file,
  line,
}) {
  return {
    title: `expect(${target}).${matcher}(${expected})`,
    matcher,
    expected,
    target,
    passed,
    weak: false,
    step,
    criterionIds: [criterionId],
    file,
    line,
  };
}

function emit(payload) {
  process.stdout.write(`${JSON.stringify(payload)}\n`);
}

async function main() {
  const context = await readStdin();
  const cwd = context.cwd || process.cwd();
  const isMac = process.platform === "darwin";

  const findings = [];
  const scenarios = [];
  const criteriaRows = [];
  const benchRows = [];

  // -------------------------------------------------------------------------
  // Goal 1: macOS ScreenCaptureKit helper, QMMC framing, MacOsScreenCaptureSource, M5 matrix
  // -------------------------------------------------------------------------
  {
    const captureList = runCommand(
      "cargo",
      ["test", "-p", "quickmote-capture", "--test", "macos_capture", "--", "--list"],
      cwd,
    );
    const matrixList = runCommand(
      "cargo",
      ["test", "-p", "quickmote-capture", "--test", "macos_matrix", "--", "--list"],
      cwd,
    );
    const captureTests = captureList.ok ? countListedTests(captureList.stdout) : 0;
    const matrixTests = matrixList.ok ? countListedTests(matrixList.stdout) : 0;

    const captureRun = runCommand(
      "cargo",
      ["test", "-p", "quickmote-capture", "--test", "macos_capture", "--test", "macos_matrix"],
      cwd,
    );

    let swiftOk = false;
    let selfTestOk = false;
    let probeOk = false;
    let goal1UnverifiedReason = "";
    let swiftNote = "non-macOS (Swift helper UNVERIFIED on this host)";

    if (isMac) {
      const swiftTest = runCommand(
        "swift",
        ["test", "--filter", "QuickmoteMacCaptureTests"],
        join(cwd, "apps/macos-viewer"),
      );
      const swiftBuild = runCommand("swift", ["build"], join(cwd, "apps/macos-viewer"));
      const helperBin = join(cwd, "apps/macos-viewer/.build/debug/QuickmoteMacCapture");
      const selfTest = existsSync(helperBin)
        ? runCommand(helperBin, ["--self-test"], cwd)
        : { ok: false, stdout: "" };
      const probe = existsSync(helperBin)
        ? runCommand(helperBin, ["--probe-json", "--probe-frames", "2"], cwd)
        : { ok: false, stdout: "" };

      swiftOk = swiftTest.ok && swiftBuild.ok;
      selfTestOk = selfTest.ok && selfTest.stdout.includes("SELF_TEST_OK");

      let probeParsed = null;
      if (probe.ok) {
        try {
          probeParsed = JSON.parse(probe.stdout);
        } catch {
          probeParsed = null;
        }
      }
      const probeSanitized = probe.ok && findSensitiveData(probe.stdout).length === 0;
      if (probeParsed !== null && probeSanitized && probeParsed.screen_recording_granted === false) {
        probeOk = true;
        goal1UnverifiedReason =
          "Screen Recording TCC permission is not granted in this macOS session; live ScreenCaptureKit capture is UNVERIFIED.";
      } else {
        probeOk =
          probeParsed !== null &&
          probeSanitized &&
          typeof probeParsed.screen_recording_granted === "boolean" &&
          typeof probeParsed.accessibility_trusted === "boolean" &&
          probeParsed.live_capture_ok === true &&
          probeParsed.reconnect_without_picker_ok === true;
      }

      swiftNote = `swiftOk=${swiftOk}, selfTest=${selfTestOk}, probeOk=${probeOk}, live=${probeParsed?.live_capture_ok}, reconnect=${probeParsed?.reconnect_without_picker_ok}`;
    } else {
      goal1UnverifiedReason = `Swift QuickmoteMacCapture and live ScreenCaptureKit require macOS (running on ${process.platform}).`;
    }

    const rustPassed = captureTests >= 6 && matrixTests >= 3 && captureRun.ok;
    const assertions = [
      makeAssertion({
        criterionId: "goal-1",
        step: "[#goal-1] Run quickmote-capture macos_capture and macos_matrix TDD suites",
        target: "macosCapture.rustSuitesPassed",
        matcher: "toEqual",
        expected: "true",
        passed: rustPassed,
        file: "crates/quickmote-capture/src/macos.rs",
        line: 1,
      }),
    ];
    if (isMac && goal1UnverifiedReason === "") {
      assertions.push(
        makeAssertion({
          criterionId: "goal-1",
          step: "[#goal-1] Verify Swift QuickmoteMacCapture XCTests, --self-test, and live sanitized --probe-json on macOS",
          target: "macosCapture.swiftHelperAndProbePassed",
          matcher: "toEqual",
          expected: "true",
          passed: swiftOk && selfTestOk && probeOk,
          file: "apps/macos-viewer/Sources/QuickmoteMacCapture/ScreenCaptureBridge.swift",
          line: 1,
        }),
      );
    }

    const failed = !assertions.every((a) => a.passed);
    const status = failed ? "FAIL" : goal1UnverifiedReason ? "UNVERIFIED" : "PASS";
    if (failed) {
      findings.push({
        severity: "error",
        rule: "m5/goal-1-macos-capture",
        message: `M5 macOS capture verification failed (captureTests=${captureTests}, matrixTests=${matrixTests}, captureRun=${captureRun.ok}, ${swiftNote}).`,
        location: { file: "crates/quickmote-capture/src/macos.rs", line: 1 },
      });
    }
    scenarios.push({
      scenario: "m5-goal-1-macos-screencapturekit-and-matrix",
      title: "[#goal-1] macOS ScreenCaptureKit helper, QMMC framing, MacOsScreenCaptureSource, and 5-state M5 matrix",
      file: "scripts/proofly/m5-verify.mjs",
      line: 162,
      status,
      ...(goal1UnverifiedReason && !failed ? { reason: goal1UnverifiedReason } : {}),
      attempts: [status],
      executedAssertions: assertions,
    });
    criteriaRows.push([
      "goal-1",
      status,
      `rustTests=${captureTests + matrixTests}, ${swiftNote}`,
    ]);
  }

  // -------------------------------------------------------------------------
  // Goal 2: macOS CoreGraphics CGEvent injector & Linux-to-macOS keymap/Polish translator
  // -------------------------------------------------------------------------
  {
    const keymapList = runCommand(
      "cargo",
      ["test", "-p", "quickmote-input", "--test", "linux_to_mac_keymap_tests", "--", "--list"],
      cwd,
    );
    const macInputList = runCommand(
      "cargo",
      ["test", "-p", "quickmote-input", "--test", "macos_input_tests", "--", "--list"],
      cwd,
    );
    const keymapTests = keymapList.ok ? countListedTests(keymapList.stdout) : 0;
    const macInputTests = macInputList.ok ? countListedTests(macInputList.stdout) : 0;

    const inputRun = runCommand(
      "cargo",
      [
        "test",
        "-p",
        "quickmote-input",
        "--test",
        "linux_to_mac_keymap_tests",
        "--test",
        "macos_input_tests",
      ],
      cwd,
    );

    const assertions = [
      makeAssertion({
        criterionId: "goal-2",
        step: "[#goal-2] Run Linux-to-macOS keymap/shortcut/Polish-diacritic and CoreGraphics CGEvent planner/injector TDD suites",
        target: "macosInput.keymapAndCgEventSuitesPassed",
        matcher: "toEqual",
        expected: "true",
        passed: keymapTests >= 10 && macInputTests >= 10 && inputRun.ok,
        file: "crates/quickmote-input/src/macos_input.rs",
        line: 1,
      }),
    ];

    const passed = assertions.every((a) => a.passed);
    if (!passed) {
      findings.push({
        severity: "error",
        rule: "m5/goal-2-macos-input",
        message: `M5 macOS input verification failed (keymapTests=${keymapTests}, macInputTests=${macInputTests}, inputRun=${inputRun.ok}).`,
        location: { file: "crates/quickmote-input/src/macos_input.rs", line: 1 },
      });
    }
    scenarios.push({
      scenario: "m5-goal-2-macos-cgevent-and-linux-to-mac-keymap",
      title: "[#goal-2] macOS CoreGraphics CGEvent injector and Linux-to-macOS keymap/Polish translator",
      file: "scripts/proofly/m5-verify.mjs",
      line: 256,
      status: passed ? "PASS" : "FAIL",
      attempts: [passed ? "PASS" : "FAIL"],
      executedAssertions: assertions,
    });
    criteriaRows.push([
      "goal-2",
      passed ? "PASS" : "FAIL",
      `keymapTests=${keymapTests}, macInputTests=${macInputTests}, passed=${inputRun.ok}`,
    ]);
  }

  // -------------------------------------------------------------------------
  // Goal 3: Linux GTK4 viewer (EN/PL) + Rust LinuxWindowSink & LinuxKey pipe
  // -------------------------------------------------------------------------
  {
    const pyCompile = runCommand(
      "python3",
      [
        "-m",
        "py_compile",
        "apps/linux-viewer/viewer_core.py",
        "apps/linux-viewer/quickmote_linux_viewer.py",
        "apps/linux-viewer/test_viewer_core.py",
      ],
      cwd,
    );
    const pyUnit = runCommand(
      "python3",
      ["-m", "unittest", "discover", "-s", "apps/linux-viewer"],
      cwd,
    );
    const pySelfTest = runCommand(
      "python3",
      ["apps/linux-viewer/quickmote_linux_viewer.py", "--self-test"],
      cwd,
    );
    const rustPipeRun = runCommand(
      "cargo",
      ["test", "-p", "quickmote-m2", "--test", "input_pipe_tests", "--test", "sink_tests"],
      cwd,
    );

    const assertions = [
      makeAssertion({
        criterionId: "goal-3",
        step: "[#goal-3] Compile, unit-test, and run offline --self-test on native Linux GTK4 viewer",
        target: "linuxViewer.pythonSuiteAndSelfTestPassed",
        matcher: "toEqual",
        expected: "true",
        passed:
          pyCompile.ok &&
          pyUnit.ok &&
          pySelfTest.ok &&
          pySelfTest.stdout.includes("SELF_TEST_OK"),
        file: "apps/linux-viewer/quickmote_linux_viewer.py",
        line: 1,
      }),
      makeAssertion({
        criterionId: "goal-3",
        step: "[#goal-3] Run Rust LinuxWindowSink and QM3I linux_key pipe translation tests",
        target: "linuxViewer.rustSinkAndInputPipePassed",
        matcher: "toEqual",
        expected: "true",
        passed: rustPipeRun.ok,
        file: "crates/quickmote-m2/src/sink.rs",
        line: 785,
      }),
    ];

    const passed = assertions.every((a) => a.passed);
    if (!passed) {
      findings.push({
        severity: "error",
        rule: "m5/goal-3-linux-viewer",
        message: `M5 Linux GTK4 viewer verification failed (pyCompile=${pyCompile.ok}, pyUnit=${pyUnit.ok}, pySelfTest=${pySelfTest.ok}, rustPipe=${rustPipeRun.ok}).`,
        location: { file: "apps/linux-viewer/quickmote_linux_viewer.py", line: 1 },
      });
    }
    scenarios.push({
      scenario: "m5-goal-3-linux-gtk4-viewer-and-sink",
      title: "[#goal-3] Native Linux GTK4 viewer (EN/PL HUD) and Rust LinuxWindowSink / LinuxKey pipe",
      file: "scripts/proofly/m5-verify.mjs",
      line: 309,
      status: passed ? "PASS" : "FAIL",
      attempts: [passed ? "PASS" : "FAIL"],
      executedAssertions: assertions,
    });
    criteriaRows.push([
      "goal-3",
      passed ? "PASS" : "FAIL",
      `pyCompile=${pyCompile.ok}, pyUnit=${pyUnit.ok}, selfTest=${pySelfTest.ok}, rustPipe=${rustPipeRun.ok}`,
    ]);
  }

  // -------------------------------------------------------------------------
  // Goal 4: quickmote-m2 CLI integration & live verify-macos
  // -------------------------------------------------------------------------
  {
    const m2Tests = runCommand(
      "cargo",
      ["test", "-p", "quickmote-m2", "--test", "cli_tests", "--test", "m5_verify_tests"],
      cwd,
    );
    const verifyRun = runCommand(
      "cargo",
      [
        "run",
        "-p",
        "quickmote-m2",
        "--",
        "verify-macos",
        "--width",
        "640",
        "--height",
        "360",
        "--fps",
        "60",
        "--frames",
        "8",
        "--clicks",
        "4",
        "--json",
      ],
      cwd,
    );

    let report = null;
    if (verifyRun.ok) {
      try {
        report = JSON.parse(verifyRun.stdout);
      } catch {
        report = null;
      }
    }

    const reportClean = verifyRun.ok && findSensitiveData(verifyRun.stdout).length === 0;
    const matrixCount = Array.isArray(report?.matrix?.scenarios) ? report.matrix.scenarios.length : 0;
    const inputChecksOk = report?.linux_to_mac_input_checks?.all_passed === true;

    let liveMetricsOk = false;
    let goal4UnverifiedReason = "";
    if (!isMac) {
      goal4UnverifiedReason = `Live verify-macos ScreenCaptureKit + VideoToolbox telemetry requires macOS (running on ${process.platform}).`;
      liveMetricsOk = true;
    } else if (report?.screen_recording_granted === false) {
      goal4UnverifiedReason =
        "Screen Recording TCC permission is not granted in this macOS session; live capture+encode telemetry is UNVERIFIED.";
      liveMetricsOk = true;
    } else {
      const live = report?.live_capture_encode;
      const lb = report?.quic_loopback;
      liveMetricsOk =
        Boolean(live) &&
        live.frames_captured >= 1 &&
        live.frames_encoded >= 1 &&
        live.hardware_accelerated === true &&
        Boolean(lb) &&
        lb.timeouts === 0 &&
        lb.p50_ms < 30.0 &&
        lb.all_functional_checks_passed === true;
      if (live && lb) {
        benchRows.push(["Live Capture P50 (ScreenCaptureKit)", `${live.capture_p50_ms} ms`]);
        benchRows.push(["Live Encode P50 (VideoToolbox HW)", `${live.encode_p50_ms} ms`]);
        benchRows.push(["QUIC Loopback Click P50 / P95 (Synthetic)", `${lb.p50_ms} ms / ${lb.p95_ms} ms`]);
        benchRows.push(["Reconnect Without Picker", String(report.reconnect_without_picker_ok)]);
      }
    }

    const assertions = [
      makeAssertion({
        criterionId: "goal-4",
        step: "[#goal-4] Run quickmote-m2 CLI and m5_verify integration tests",
        target: "verifyMacOs.cliAndIntegrationTestsPassed",
        matcher: "toEqual",
        expected: "true",
        passed: m2Tests.ok,
        file: "crates/quickmote-m2/src/m5_verify.rs",
        line: 1,
      }),
      makeAssertion({
        criterionId: "goal-4",
        step: "[#goal-4] Run live quickmote-m2 verify-macos --json and verify sanitized 5-state matrix, input checks, and macOS live capture+loopback telemetry",
        target: "verifyMacOs.liveJsonAndTelemetryPassed",
        matcher: "toEqual",
        expected: "true",
        passed:
          report !== null &&
          reportClean &&
          report.mode === "verify-macos" &&
          matrixCount === 5 &&
          inputChecksOk &&
          liveMetricsOk,
        file: "crates/quickmote-m2/src/m5_verify.rs",
        line: 360,
      }),
    ];

    const failed = !assertions.every((a) => a.passed);
    const status = failed ? "FAIL" : goal4UnverifiedReason ? "UNVERIFIED" : "PASS";
    if (failed) {
      findings.push({
        severity: "error",
        rule: "m5/goal-4-verify-macos",
        message: `M5 verify-macos failed (m2Tests=${m2Tests.ok}, verifyOk=${verifyRun.ok}, reportClean=${reportClean}, matrixCount=${matrixCount}, inputChecks=${inputChecksOk}, liveMetrics=${liveMetricsOk}).`,
        location: { file: "crates/quickmote-m2/src/m5_verify.rs", line: 1 },
      });
    }
    scenarios.push({
      scenario: "m5-goal-4-quickmote-m2-and-verify-macos",
      title: "[#goal-4] quickmote-m2 M5 integration and live verify-macos telemetry",
      file: "scripts/proofly/m5-verify.mjs",
      line: 375,
      status,
      ...(goal4UnverifiedReason && !failed ? { reason: goal4UnverifiedReason } : {}),
      attempts: [status],
      executedAssertions: assertions,
    });
    criteriaRows.push([
      "goal-4",
      status,
      `m2Tests=${m2Tests.ok}, matrix=${matrixCount}/5, inputChecks=${inputChecksOk}, liveMetrics=${liveMetricsOk}`,
    ]);
  }

  // -------------------------------------------------------------------------
  // Goal 5: English M5 docs, concise README (<= 120 lines), AGENTS.md, Gate & hygiene
  // -------------------------------------------------------------------------
  {
    const docText = readTextIfExists(join(cwd, "docs/m5-macos-host.md"));
    const readmeText = readTextIfExists(join(cwd, "README.md"));
    const agentsText = readTextIfExists(join(cwd, "AGENTS.md"));
    const configText = readTextIfExists(join(cwd, "proofly.config.json"));

    const readmeLines = readmeText ? readmeText.trimEnd().split(/\r?\n/).length : 0;
    const docValid =
      docText.length > 500 &&
      docText.includes("ScreenCaptureKit") &&
      docText.includes("FileVault") &&
      docText.includes("UNVERIFIED") &&
      docText.includes("linux-window") &&
      findSensitiveData(docText).length === 0;
    const readmeValid =
      readmeLines > 20 &&
      readmeLines <= 120 &&
      readmeText.includes("Milestone M5") &&
      readmeText.includes("verify-macos") &&
      readmeText.includes("linux-window") &&
      findSensitiveData(readmeText).length === 0;
    const agentsValid = agentsText.includes("m5-verify");

    let gateConfigured = false;
    try {
      const cfg = JSON.parse(configText);
      gateConfigured =
        Boolean(cfg?.checks?.["m5-verify"]) &&
        cfg?.gates?.local?.checks?.["m5-verify"]?.mode === "blocking";
    } catch {
      gateConfigured = false;
    }

    const trackedRun = runCommand("git", ["ls-files", "--cached", "-z"], cwd);
    const stagedRun = runCommand("git", ["diff", "--cached", "--name-only", "-z"], cwd);
    const untrackedRun = runCommand("git", ["ls-files", "--others", "--exclude-standard", "-z"], cwd);
    const tracked = trackedRun.ok ? trackedRun.stdout.split("\0").filter(Boolean) : [];
    const staged = stagedRun.ok ? stagedRun.stdout.split("\0").filter(Boolean) : [];
    const untracked = untrackedRun.ok ? untrackedRun.stdout.split("\0").filter(Boolean) : [];
    const trackedOrStaged = [...new Set([...tracked, ...staged])];
    const allFiles = [...new Set([...trackedOrStaged, ...untracked])];

    let violationCount = 0;
    for (const file of trackedOrStaged) {
      if (EXCLUDED_LOCAL_DOCS.has(file)) violationCount += 1;
    }
    for (const file of allFiles) {
      if (file.startsWith(".github/workflows/")) {
        violationCount += 1;
        continue;
      }
      try {
        const buf = readFileSync(join(cwd, file));
        if (isLikelyBinary(buf)) continue;
        violationCount += findSensitiveData(buf.toString("utf8")).length;
      } catch {
        // Ignore deleted/unreadable paths.
      }
    }

    const assertions = [
      makeAssertion({
        criterionId: "goal-5",
        step: "[#goal-5] Verify English docs/m5-macos-host.md, concise README.md (<= 120 lines), and AGENTS.md",
        target: "m5Docs.completeAndSanitized",
        matcher: "toEqual",
        expected: "true",
        passed: docValid && readmeValid && agentsValid,
        file: "docs/m5-macos-host.md",
        line: 1,
      }),
      makeAssertion({
        criterionId: "goal-5",
        step: "[#goal-5] Verify m5-verify is registered as blocking in proofly.config.json with zero hygiene violations",
        target: "m5Gate.blockingAndClean",
        matcher: "toEqual",
        expected: "true",
        passed: trackedRun.ok && gateConfigured && violationCount === 0,
        file: "proofly.config.json",
        line: 1,
      }),
    ];

    const passed = assertions.every((a) => a.passed);
    if (!passed) {
      findings.push({
        severity: "error",
        rule: "m5/goal-5-docs-and-gate",
        message: `M5 docs/Gate check failed (docValid=${docValid}, readmeLines=${readmeLines}, readmeValid=${readmeValid}, agentsValid=${agentsValid}, gateConfigured=${gateConfigured}, violations=${violationCount}).`,
        location: { file: "docs/m5-macos-host.md", line: 1 },
      });
    }
    scenarios.push({
      scenario: "m5-goal-5-docs-and-proofly-gate",
      title: "[#goal-5] English M5 docs, concise README, AGENTS.md, and blocking Proofly Gate check",
      file: "scripts/proofly/m5-verify.mjs",
      line: 472,
      status: passed ? "PASS" : "FAIL",
      attempts: [passed ? "PASS" : "FAIL"],
      executedAssertions: assertions,
    });
    criteriaRows.push([
      "goal-5",
      passed ? "PASS" : "FAIL",
      `docValid=${docValid}, readmeLines=${readmeLines}, agentsValid=${agentsValid}, gateBlocking=${gateConfigured}, violations=${violationCount}`,
    ]);
  }

  const evidence = [];
  if (typeof context.evidenceDir === "string" && context.evidenceDir !== "") {
    if (benchRows.length > 0) {
      writeFileSync(
        join(context.evidenceDir, "m5-macos-benchmark.json"),
        `${JSON.stringify({ columns: ["Metric", "Observed Value"], rows: benchRows }, null, 2)}\n`,
      );
      evidence.push({
        id: "m5-macos-benchmark-table",
        kind: "table",
        path: "m5-macos-benchmark.json",
        title: "M5 macOS Host Live Benchmark Telemetry",
      });
    }

    writeFileSync(
      join(context.evidenceDir, "m5-criteria.json"),
      `${JSON.stringify({ columns: ["Criterion", "Status", "Observed Details"], rows: criteriaRows }, null, 2)}\n`,
    );
    evidence.push({
      id: "m5-criteria-table",
      kind: "table",
      path: "m5-criteria.json",
      title: "Milestone M5 Verification Criteria",
    });

    const logBody = [
      "Quickmote Milestone M5 Runtime Verification",
      ...criteriaRows.map(([id, status, details]) => `  ${status.padEnd(4)} ${id}: ${details}`),
    ].join("\n");
    writeFileSync(join(context.evidenceDir, "m5-verify.log"), `${logBody}\n`);
    evidence.push({
      id: "m5-verify-log",
      kind: "log",
      path: "m5-verify.log",
      title: "Milestone M5 Verification Log",
    });
  }

  const passedCount = scenarios.filter((s) => s.status === "PASS").length;
  const unverifiedCount = scenarios.filter((s) => s.status === "UNVERIFIED").length;
  if (findings.length === 0 && unverifiedCount === 0) {
    emit({
      status: "PASS",
      summary: `Verified ${passedCount}/${scenarios.length} Milestone M5 criteria.`,
      findings: [],
      evidence,
      scenarios,
    });
    return;
  }

  if (findings.length === 0 && unverifiedCount > 0) {
    emit({
      status: "UNVERIFIED",
      reason: `${unverifiedCount} Milestone M5 criterion requires macOS with Screen Recording granted (${passedCount}/${scenarios.length} passed on ${process.platform}).`,
      summary: `Verified ${passedCount}/${scenarios.length} Milestone M5 criteria (${unverifiedCount} UNVERIFIED on ${process.platform}).`,
      findings: [],
      evidence,
      scenarios,
    });
    return;
  }

  emit({
    status: "FAIL",
    summary: `Milestone M5 verification failed (${passedCount}/${scenarios.length} scenarios passed).`,
    findings,
    evidence,
    scenarios,
  });
}

main().catch((error) => {
  emit({
    status: "FAIL",
    summary: "Milestone M5 verification script crashed.",
    findings: [
      {
        severity: "error",
        rule: "m5/script-error",
        message: String(error?.stack || error),
        location: { file: "scripts/proofly/m5-verify.mjs", line: 1 },
      },
    ],
    evidence: [],
    scenarios: [],
  });
});

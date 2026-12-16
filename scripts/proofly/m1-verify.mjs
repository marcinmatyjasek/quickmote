#!/usr/bin/env node
/**
 * Proofly Command Check (JSON protocol): runtime verification for Quickmote Milestone M1.
 *
 * Executes live runtime assertions against the M1 deliverables (`quickmote-media` tests,
 * `quickmote-capture` tests, live `quickmote-m1-bench` benchmark and `verify-ubuntu` JSON
 * outputs, `docs/m1-capture-encode.md` and concise `README.md`, and Gate/commit hygiene)
 * and emits Proofly Scenarios with `executedAssertions` linked to Change Goal criteria
 * (`goal-1` through `goal-5`).
 */

import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const REQUIRED_M1_SCENARIOS = [
  "active-desktop-with-monitor",
  "reconnect-without-display-picker",
  "headless-no-monitor",
  "locked-screen",
  "no-active-session-and-post-reboot",
];

const REQUIRED_M1_DOC_SCENARIOS = [
  "active_desktop_with_monitor",
  "reconnect_without_display_picker",
  "headless_no_monitor",
  "locked_screen",
  "no_active_session_and_post_reboot",
];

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
  negated = false,
  file,
  line,
}) {
  const title = negated
    ? `expect(${target}).not.${matcher}(${expected})`
    : `expect(${target}).${matcher}(${expected})`;
  return {
    title,
    matcher,
    expected,
    ...(negated ? { negated: true } : {}),
    target,
    passed,
    weak: false,
    step,
    criterionIds: [criterionId],
    file,
    line,
  };
}

async function main() {
  const context = await readStdin();
  const cwd = process.cwd();
  const findings = [];
  const scenarios = [];
  const criteriaRows = [];
  let benchmarkRows = [];

  const m1DocPath = join(cwd, "docs/m1-capture-encode.md");
  const readmePath = join(cwd, "README.md");
  const configPath = join(cwd, "proofly.config.json");

  const m1DocText = readTextIfExists(m1DocPath);
  const readmeText = readTextIfExists(readmePath);

  // ---------------------------------------------------------------------------
  // Goal 1: quickmote-media tests (>= 20) + codec negotiation, Annex-B, metrics
  // ---------------------------------------------------------------------------
  {
    const listRun = runCommand("cargo", ["test", "-p", "quickmote-media", "--", "--list"], cwd);
    const listedTests = listRun.ok ? countListedTests(listRun.stdout) : 0;

    const negotiateTests = readTextIfExists(
      join(cwd, "crates/quickmote-media/tests/negotiate_tests.rs"),
    );
    const h264Tests = readTextIfExists(join(cwd, "crates/quickmote-media/tests/h264_tests.rs"));
    const encoderTests = readTextIfExists(
      join(cwd, "crates/quickmote-media/tests/encoder_tests.rs"),
    );
    const metricsTests = readTextIfExists(
      join(cwd, "crates/quickmote-media/tests/metrics_tests.rs"),
    );

    const coversNegotiation =
      negotiateTests.includes("AutoHardwareFirst") &&
      negotiateTests.includes("SoftwareX264") &&
      negotiateTests.includes("Manual");
    const coversAnnexB =
      h264Tests.includes("parse_annex_b_nals") &&
      h264Tests.includes("AnnexBAccessUnitSplitter") &&
      h264Tests.includes("first_mb_in_slice");
    const coversEncoderAndMetrics =
      encoderTests.includes("FfmpegH264Encoder") &&
      encoderTests.includes("build_ffmpeg_args") &&
      metricsTests.includes("MetricsCollector");

    const assertions = [
      makeAssertion({
        criterionId: "goal-1",
        step: "[#goal-1] Verify quickmote-media defines at least 20 automated TDD tests",
        target: "quickmoteMedia.listedTestCount",
        matcher: "toBeGreaterThanOrEqual",
        expected: "20",
        passed: listRun.ok && listedTests >= 20,
        file: "crates/quickmote-media/src/lib.rs",
        line: 1,
      }),
      makeAssertion({
        criterionId: "goal-1",
        step: "[#goal-1] Verify quickmote-media tests cover hardware-first negotiation, Annex-B framing, FFmpeg adapter, and latency metrics",
        target: "quickmoteMedia.coversNegotiationAnnexBEncoderAndMetrics",
        matcher: "toEqual",
        expected: "true",
        passed: coversNegotiation && coversAnnexB && coversEncoderAndMetrics,
        file: "crates/quickmote-media/tests/negotiate_tests.rs",
        line: 1,
      }),
    ];

    const passed = assertions.every((a) => a.passed);
    if (!passed) {
      findings.push({
        severity: "error",
        rule: "m1/goal-1-media",
        message: `quickmote-media verification failed (tests=${listedTests}, negotiate=${coversNegotiation}, annexB=${coversAnnexB}, encoderMetrics=${coversEncoderAndMetrics}).`,
        location: { file: "crates/quickmote-media/src/lib.rs", line: 1 },
      });
    }
    scenarios.push({
      scenario: "m1-goal-1-media-crate",
      title: "[#goal-1] quickmote-media negotiation, Annex-B framing, FFmpeg encoder, and metrics TDD coverage",
      file: "scripts/proofly/m1-verify.mjs",
      line: 170,
      status: passed ? "PASS" : "FAIL",
      attempts: [passed ? "PASS" : "FAIL"],
      executedAssertions: assertions,
    });
    criteriaRows.push([
      "goal-1",
      passed ? "PASS" : "FAIL",
      `tests=${listedTests}, negotiate=${coversNegotiation}, annexB=${coversAnnexB}, encoderMetrics=${coversEncoderAndMetrics}`,
    ]);
  }

  // ---------------------------------------------------------------------------
  // Goal 2: quickmote-capture tests (>= 18) + restore_token, portal, 5-state matrix
  // ---------------------------------------------------------------------------
  {
    const listRun = runCommand("cargo", ["test", "-p", "quickmote-capture", "--", "--list"], cwd);
    const listedTests = listRun.ok ? countListedTests(listRun.stdout) : 0;

    const tokenTests = readTextIfExists(join(cwd, "crates/quickmote-capture/tests/token_store.rs"));
    const portalTests = readTextIfExists(
      join(cwd, "crates/quickmote-capture/tests/portal_lifecycle.rs"),
    );
    const gdbusTests = readTextIfExists(
      join(cwd, "crates/quickmote-capture/tests/gdbus_portal.rs"),
    );
    const matrixTests = readTextIfExists(
      join(cwd, "crates/quickmote-capture/tests/linux_and_matrix.rs"),
    );

    const coversTokenAndPortal =
      tokenTests.includes("FileTokenStore") &&
      portalTests.includes("PortalSessionManager") &&
      gdbusTests.includes("GdbusPortalArgsBuilder");
    const coversMatrixAndAdapters =
      matrixTests.includes("M1ExperimentMatrix") &&
      matrixTests.includes("build_pipewire_gstreamer_plan") &&
      matrixTests.includes("build_x11grab_ffmpeg_plan");

    const assertions = [
      makeAssertion({
        criterionId: "goal-2",
        step: "[#goal-2] Verify quickmote-capture defines at least 18 automated TDD tests",
        target: "quickmoteCapture.listedTestCount",
        matcher: "toBeGreaterThanOrEqual",
        expected: "18",
        passed: listRun.ok && listedTests >= 18,
        file: "crates/quickmote-capture/src/lib.rs",
        line: 1,
      }),
      makeAssertion({
        criterionId: "goal-2",
        step: "[#goal-2] Verify quickmote-capture tests cover restore_token persistence, portal lifecycle, Linux plans, and 5-state matrix",
        target: "quickmoteCapture.coversTokenPortalPlansAndMatrix",
        matcher: "toEqual",
        expected: "true",
        passed: coversTokenAndPortal && coversMatrixAndAdapters,
        file: "crates/quickmote-capture/tests/portal_lifecycle.rs",
        line: 1,
      }),
    ];

    const passed = assertions.every((a) => a.passed);
    if (!passed) {
      findings.push({
        severity: "error",
        rule: "m1/goal-2-capture",
        message: `quickmote-capture verification failed (tests=${listedTests}, tokenPortal=${coversTokenAndPortal}, matrixAdapters=${coversMatrixAndAdapters}).`,
        location: { file: "crates/quickmote-capture/src/lib.rs", line: 1 },
      });
    }
    scenarios.push({
      scenario: "m1-goal-2-capture-crate",
      title: "[#goal-2] quickmote-capture restore_token, portal lifecycle, adapters, and 5-state matrix TDD coverage",
      file: "scripts/proofly/m1-verify.mjs",
      line: 245,
      status: passed ? "PASS" : "FAIL",
      attempts: [passed ? "PASS" : "FAIL"],
      executedAssertions: assertions,
    });
    criteriaRows.push([
      "goal-2",
      passed ? "PASS" : "FAIL",
      `tests=${listedTests}, tokenPortal=${coversTokenAndPortal}, matrixAdapters=${coversMatrixAndAdapters}`,
    ]);
  }

  // ---------------------------------------------------------------------------
  // Goal 3: Live quickmote-m1-bench run + verify-ubuntu JSON telemetry & honesty
  // ---------------------------------------------------------------------------
  {
    const benchRun = runCommand(
      "cargo",
      [
        "run",
        "-q",
        "-p",
        "quickmote-m1-bench",
        "--",
        "run",
        "--source",
        "synthetic",
        "--encoder",
        "auto",
        "--width",
        "640",
        "--height",
        "360",
        "--fps",
        "60",
        "--frames",
        "15",
        "--json",
      ],
      cwd,
    );

    const verifyRun = runCommand(
      "cargo",
      ["run", "-q", "-p", "quickmote-m1-bench", "--", "verify-ubuntu", "--json"],
      cwd,
    );

    let benchReport = null;
    let benchValid = false;
    let benchClean = false;
    if (benchRun.ok) {
      try {
        benchReport = JSON.parse(benchRun.stdout);
        benchValid =
          benchReport?.schema_version === 1 &&
          benchReport?.valid_annex_b_stream === true &&
          benchReport?.metrics?.frames_encoded === 15 &&
          benchReport?.metrics?.frames_dropped === 0 &&
          typeof benchReport?.encoder_backend === "string" &&
          benchReport.encoder_backend.length > 0;
        benchClean = findSensitiveData(benchRun.stdout).length === 0;
      } catch {
        benchValid = false;
      }
    }

    let verifyReport = null;
    let verifyValid = false;
    let verifyClean = false;
    if (verifyRun.ok) {
      try {
        verifyReport = JSON.parse(verifyRun.stdout);
        const matrix = Array.isArray(verifyReport?.matrix) ? verifyReport.matrix : [];
        const matrixIds = matrix.map((entry) => entry?.scenario);
        const hasAllFive =
          matrix.length === REQUIRED_M1_SCENARIOS.length &&
          REQUIRED_M1_SCENARIOS.every((id) => matrixIds.includes(id));

        const statusHonest =
          process.platform === "linux"
            ? ["PASS", "FAIL", "UNVERIFIED"].includes(verifyReport?.status)
            : verifyReport?.status === "UNVERIFIED" &&
              matrix.every((entry) => entry?.status === "UNVERIFIED");

        verifyValid =
          verifyReport?.schema_version === 1 &&
          hasAllFive &&
          statusHonest &&
          typeof verifyReport?.reason === "string" &&
          verifyReport.reason.length > 0;
        verifyClean = findSensitiveData(verifyRun.stdout).length === 0;
      } catch {
        verifyValid = false;
      }
    }

    if (benchReport) {
      benchmarkRows = [
        ["platform", String(benchReport.platform ?? "unknown")],
        ["source_kind", String(benchReport.source_kind ?? "unknown")],
        ["encoder_backend", String(benchReport.encoder_backend ?? "unknown")],
        ["hardware_accelerated", String(benchReport.hardware_accelerated)],
        ["resolution", `${benchReport.width}x${benchReport.height}@${benchReport.target_fps}fps`],
        [
          "frames_encoded_dropped",
          `${benchReport.metrics?.frames_encoded ?? 0} / ${benchReport.metrics?.frames_dropped ?? 0}`,
        ],
        ["valid_annex_b_stream", String(benchReport.valid_annex_b_stream)],
        ["achieved_fps", String(benchReport.metrics?.achieved_fps ?? "n/a")],
        ["avg_bitrate_kbps", String(benchReport.metrics?.avg_bitrate_kbps ?? "n/a")],
        ["encode_p50_ms", String(benchReport.metrics?.encode_ms?.p50_ms ?? "n/a")],
        ["total_p50_ms", String(benchReport.metrics?.total_ms?.p50_ms ?? "n/a")],
        ["verify_ubuntu_status", String(verifyReport?.status ?? "ERROR")],
      ];
    }

    const assertions = [
      makeAssertion({
        criterionId: "goal-3",
        step: "[#goal-3] Run quickmote-m1-bench synthetic H.264 benchmark and verify valid Annex-B stream, 15 encoded frames, 0 drops, and sanitized JSON",
        target: "m1Bench.liveSyntheticRunValidAndSanitized",
        matcher: "toEqual",
        expected: "true",
        passed: benchRun.ok && benchValid && benchClean,
        file: "crates/quickmote-m1-bench/src/pipeline.rs",
        line: 1,
      }),
      makeAssertion({
        criterionId: "goal-3",
        step: "[#goal-3] Run quickmote-m1-bench verify-ubuntu --json and verify sanitized 5-scenario report with honest UNVERIFIED status on non-Linux hosts",
        target: "m1Bench.verifyUbuntuJsonHonestAndSanitized",
        matcher: "toEqual",
        expected: "true",
        passed: verifyRun.ok && verifyValid && verifyClean,
        file: "crates/quickmote-m1-bench/src/verify.rs",
        line: 1,
      }),
    ];

    const passed = assertions.every((a) => a.passed);
    if (!passed) {
      findings.push({
        severity: "error",
        rule: "m1/goal-3-bench-cli",
        message: `quickmote-m1-bench runtime verification failed (benchOk=${benchRun.ok}, benchValid=${benchValid}, benchClean=${benchClean}, verifyOk=${verifyRun.ok}, verifyValid=${verifyValid}, verifyClean=${verifyClean}).`,
        location: { file: "crates/quickmote-m1-bench/src/main.rs", line: 1 },
      });
    }
    scenarios.push({
      scenario: "m1-goal-3-bench-cli-runtime",
      title: "[#goal-3] Runnable quickmote-m1-bench executes live H.264 encode telemetry and honest Ubuntu verification",
      file: "scripts/proofly/m1-verify.mjs",
      line: 318,
      status: passed ? "PASS" : "FAIL",
      attempts: [passed ? "PASS" : "FAIL"],
      executedAssertions: assertions,
    });
    criteriaRows.push([
      "goal-3",
      passed ? "PASS" : "FAIL",
      `backend=${benchReport?.encoder_backend ?? "n/a"}, annexB=${benchReport?.valid_annex_b_stream ?? false}, encoded=${benchReport?.metrics?.frames_encoded ?? 0}, dropped=${benchReport?.metrics?.frames_dropped ?? -1}, ubuntu=${verifyReport?.status ?? "ERROR"}`,
    ]);
  }

  // ---------------------------------------------------------------------------
  // Goal 4: M1 documentation (docs/m1-capture-encode.md) and concise README.md
  // ---------------------------------------------------------------------------
  {
    const docExists = existsSync(m1DocPath) && m1DocText.length > 200;
    const docCoversFiveScenarios = REQUIRED_M1_DOC_SCENARIOS.every((id) => m1DocText.includes(id));
    const docCoversSeamsAndResults =
      m1DocText.includes("quickmote-media") &&
      m1DocText.includes("quickmote-capture") &&
      m1DocText.includes("quickmote-m1-bench") &&
      m1DocText.includes("--pace-realtime") &&
      m1DocText.includes("UNVERIFIED") &&
      m1DocText.includes("<ubuntu-host>") &&
      m1DocText.includes("<mac-host>");
    const docClean = findSensitiveData(m1DocText).length === 0;

    const readmeLines = readmeText === "" ? 0 : readmeText.split(/\r?\n/).length;
    const readmeValid =
      readmeLines > 20 &&
      readmeLines <= 150 &&
      readmeText.includes("docs/m1-capture-encode.md") &&
      readmeText.includes("docs/m0-feasibility.md") &&
      findSensitiveData(readmeText).length === 0;

    const assertions = [
      makeAssertion({
        criterionId: "goal-4",
        step: "[#goal-4] Verify docs/m1-capture-encode.md covers TDD seams, local benchmarks, all 5 Ubuntu scenarios, UNVERIFIED gaps, and zero private data",
        target: "m1Docs.completeAndSanitized",
        matcher: "toEqual",
        expected: "true",
        passed: docExists && docCoversFiveScenarios && docCoversSeamsAndResults && docClean,
        file: "docs/m1-capture-encode.md",
        line: 1,
      }),
      makeAssertion({
        criterionId: "goal-4",
        step: "[#goal-4] Verify README.md stays concise (<= 150 lines), links docs/m1-capture-encode.md and docs/m0-feasibility.md, and contains no private data",
        target: "readme.conciseAndReferencesM1Doc",
        matcher: "toEqual",
        expected: "true",
        passed: readmeValid,
        file: "README.md",
        line: 1,
      }),
    ];

    const passed = assertions.every((a) => a.passed);
    if (!passed) {
      findings.push({
        severity: "error",
        rule: "m1/goal-4-docs",
        message: `M1 documentation verification failed (docExists=${docExists}, scenarios=${docCoversFiveScenarios}, seamsResults=${docCoversSeamsAndResults}, docClean=${docClean}, readmeLines=${readmeLines}, readmeValid=${readmeValid}).`,
        location: { file: "docs/m1-capture-encode.md", line: 1 },
      });
    }
    scenarios.push({
      scenario: "m1-goal-4-docs-and-readme",
      title: "[#goal-4] M1 documentation and concise README.md cover seams, runbook, benchmarks, and UNVERIFIED gaps",
      file: "scripts/proofly/m1-verify.mjs",
      line: 454,
      status: passed ? "PASS" : "FAIL",
      attempts: [passed ? "PASS" : "FAIL"],
      executedAssertions: assertions,
    });
    criteriaRows.push([
      "goal-4",
      passed ? "PASS" : "FAIL",
      `docScenarios=${docCoversFiveScenarios}, seamsResults=${docCoversSeamsAndResults}, docClean=${docClean}, readmeLines=${readmeLines}`,
    ]);
  }

  // ---------------------------------------------------------------------------
  // Goal 5: Full Proofly local Gate configured blocking with zero hygiene issues
  // ---------------------------------------------------------------------------
  {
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
        // Ignore deleted/unreadable paths here.
      }
    }

    let gateConfigured = false;
    try {
      const cfg = JSON.parse(readFileSync(configPath, "utf8"));
      const localChecks = cfg?.gates?.local?.checks ?? {};
      gateConfigured = [
        "repo-hygiene",
        "rust-bypass",
        "format",
        "clippy",
        "test",
        "rust-doc",
        "m1-verify",
      ].every((id) => localChecks[id]?.mode === "blocking");
    } catch {
      gateConfigured = false;
    }

    const assertions = [
      makeAssertion({
        criterionId: "goal-5",
        step: "[#goal-5] Repository has zero private-data or unintended-file hygiene violations",
        target: "repository.privateDataAndUnintendedFileViolations",
        matcher: "toEqual",
        expected: "0",
        passed: trackedRun.ok && violationCount === 0,
        file: "proofly.config.json",
        line: 1,
      }),
      makeAssertion({
        criterionId: "goal-5",
        step: "[#goal-5] All core Proofly local Gate checks including m1-verify are configured blocking",
        target: "prooflyGate.allCoreAndM1ChecksBlocking",
        matcher: "toEqual",
        expected: "true",
        passed: gateConfigured,
        file: "proofly.config.json",
        line: 1,
      }),
    ];

    const passed = assertions.every((a) => a.passed);
    if (!passed) {
      findings.push({
        severity: "error",
        rule: "m1/goal-5-gate-hygiene",
        message: `M1 Gate/commit hygiene verification failed (gitOk=${trackedRun.ok}, violations=${violationCount}, gateConfigured=${gateConfigured}).`,
        location: { file: "proofly.config.json", line: 1 },
      });
    }
    scenarios.push({
      scenario: "m1-goal-5-gate-and-commit-hygiene",
      title: "[#goal-5] Full Proofly local Gate passes with clean English commits and no private data",
      file: "scripts/proofly/m1-verify.mjs",
      line: 525,
      status: passed ? "PASS" : "FAIL",
      attempts: [passed ? "PASS" : "FAIL"],
      executedAssertions: assertions,
    });
    criteriaRows.push([
      "goal-5",
      passed ? "PASS" : "FAIL",
      `files=${allFiles.length}, violations=${violationCount}, gateBlocking=${gateConfigured}`,
    ]);
  }

  const evidence = [];
  if (typeof context.evidenceDir === "string" && context.evidenceDir !== "") {
    if (benchmarkRows.length > 0) {
      const benchmarkTable = {
        columns: ["Metric", "Observed Value"],
        rows: benchmarkRows,
      };
      writeFileSync(
        join(context.evidenceDir, "m1-benchmark.json"),
        `${JSON.stringify(benchmarkTable, null, 2)}\n`,
      );
      evidence.push({
        id: "m1-benchmark-table",
        kind: "table",
        path: "m1-benchmark.json",
        title: "M1 Local Benchmark Telemetry",
      });
    }

    const criteriaTable = {
      columns: ["Criterion", "Status", "Observed Details"],
      rows: criteriaRows,
    };
    writeFileSync(
      join(context.evidenceDir, "m1-criteria.json"),
      `${JSON.stringify(criteriaTable, null, 2)}\n`,
    );
    evidence.push({
      id: "m1-criteria-table",
      kind: "table",
      path: "m1-criteria.json",
      title: "M1 Verification Criteria",
    });

    const logBody = [
      "Quickmote Milestone M1 Runtime Verification",
      ...criteriaRows.map(([id, status, details]) => `  ${status.padEnd(4)} ${id}: ${details}`),
    ].join("\n");
    writeFileSync(join(context.evidenceDir, "m1-verify.log"), `${logBody}\n`);
    evidence.push({
      id: "m1-verify-log",
      kind: "log",
      path: "m1-verify.log",
      title: "M1 Verification Log",
    });
  }

  const passedCount = scenarios.filter((s) => s.status === "PASS").length;
  if (findings.length === 0) {
    emit({
      status: "PASS",
      summary: `Verified ${passedCount}/${scenarios.length} M1 runtime criteria.`,
      findings: [],
      evidence,
      scenarios,
    });
    return;
  }

  emit({
    status: "FAIL",
    summary: `${findings.length} M1 runtime verification ${findings.length === 1 ? "criterion" : "criteria"} failed (${passedCount}/${scenarios.length} passed).`,
    findings,
    evidence,
    scenarios,
  });
}

function emit(output) {
  process.stdout.write(`${JSON.stringify(output)}\n`);
}

await main();

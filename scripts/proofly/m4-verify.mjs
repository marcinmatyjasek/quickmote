#!/usr/bin/env node
/**
 * Proofly Command Check (JSON protocol): runtime verification for Quickmote Milestone M4.
 *
 * Executes live runtime assertions against the M4 deliverables:
 * - goal-1: In-process Apple VideoToolbox tests + live `quickmote-m2 click-latency-bench`
 *           confirming `p50_ms < 30.0` and `0` timeouts on macOS (honest fallback on non-macOS).
 * - goal-2: `quickmote-media` `quality_tests` and `adaptive_tests` listed & passing.
 * - goal-3: `quickmote-transport` `impairment_tests` + live `quickmote-m2 m4-matrix-bench`
 *           verifying FEC recovery, zero drops under isolated bandwidth cap, 0% unintended drop
 *           rate under intentional FPS adaptation, zero lost input events & bulk throttling.
 * - goal-4: `quickmote-m2` `m4_bench_tests`, live `compare-rustdesk --template` & evaluation,
 *           and `scripts/rustdesk-latency-bench.py` py_compile + `--self-test`.
 * - goal-5: `docs/m4-optimization-comparison.md`, concise `README.md` (<= 120 lines),
 *           `AGENTS.md` mentioning `m4-verify`, and Gate/repository hygiene.
 */

import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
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

function runCommand(cmd, args, cwd, extraEnv = null) {
  try {
    const stdout = execFileSync(cmd, args, {
      cwd,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
      maxBuffer: 16 * 1024 * 1024,
      ...(extraEnv ? { env: { ...process.env, ...extraEnv } } : {}),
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

function isFiniteNonNegativeNumber(value) {
  return typeof value === "number" && Number.isFinite(value) && value >= 0;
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
  const benchmarkRows = [];

  const m4DocPath = join(cwd, "docs/m4-optimization-comparison.md");
  const readmePath = join(cwd, "README.md");
  const agentsPath = join(cwd, "AGENTS.md");
  const configPath = join(cwd, "proofly.config.json");

  const m4DocText = readTextIfExists(m4DocPath);
  const readmeText = readTextIfExists(readmePath);
  const agentsText = readTextIfExists(agentsPath);

  // ---------------------------------------------------------------------------
  // Goal 1: In-process VideoToolbox tests + live click-latency-bench (< 30 ms P50 on macOS)
  // ---------------------------------------------------------------------------
  {
    const vtList = runCommand(
      "cargo",
      ["test", "-p", "quickmote-media", "--test", "videotoolbox_tests", "--", "--list"],
      cwd,
    );
    const vtTestsCount = vtList.ok ? countListedTests(vtList.stdout) : 0;
    const vtRun = runCommand(
      "cargo",
      ["test", "-q", "-p", "quickmote-media", "--test", "videotoolbox_tests"],
      cwd,
    );

    const isMacOs = process.platform === "darwin";
    let benchRun = { ok: false, stdout: "" };
    let benchReport = null;
    let benchValid = false;
    let benchClean = false;
    let p50Ms = null;
    let p95Ms = null;
    let p99Ms = null;

    if (isMacOs) {
      const clickArgs = [
        "run",
        "-q",
        "-p",
        "quickmote-m2",
        "--",
        "click-latency-bench",
        "--encoder",
        "videotoolbox",
        "--decoder",
        "videotoolbox",
        "--width",
        "1280",
        "--height",
        "720",
        "--fps",
        "60",
        "--clicks",
        "5",
        "--pace-realtime",
        "--json",
      ];
      benchRun = runCommand("cargo", clickArgs, cwd);
      if (benchRun.ok) {
        try {
          benchReport = JSON.parse(benchRun.stdout);
          p50Ms = benchReport?.click_latency?.latency_ms?.p50_ms;
          p95Ms = benchReport?.click_latency?.latency_ms?.p95_ms;
          p99Ms = benchReport?.click_latency?.latency_ms?.p99_ms;
          benchValid =
            benchReport?.schema_version === 1 &&
            benchReport?.encoder_backend === "videotoolbox" &&
            benchReport?.decoder_backend === "videotoolbox" &&
            benchReport?.click_latency?.clicks_sent === 5 &&
            benchReport?.click_latency?.clicks_detected === 5 &&
            benchReport?.click_latency?.clicks_timed_out === 0 &&
            isFiniteNonNegativeNumber(p50Ms) &&
            isFiniteNonNegativeNumber(p95Ms) &&
            isFiniteNonNegativeNumber(p99Ms) &&
            p50Ms < 30.0 &&
            p95Ms < 50.0 &&
            p99Ms < 80.0 &&
            benchReport?.click_latency?.mvp_targets?.meets_all === true;
          benchClean = findSensitiveData(benchRun.stdout).length === 0;
        } catch {
          benchValid = false;
        }
      }
    }

    if (benchReport) {
      benchmarkRows.push(
        ["click_bench_codecs", `${benchReport.encoder_backend} -> ${benchReport.decoder_backend}`],
        ["click_bench_resolution", `${benchReport.width}x${benchReport.height}@${benchReport.target_fps}fps`],
        [
          "click_bench_p50_p95_p99_ms",
          `${p50Ms ?? "n/a"} / ${p95Ms ?? "n/a"} / ${p99Ms ?? "n/a"}`,
        ],
        [
          "click_bench_detected_timeouts",
          `${benchReport.click_latency?.clicks_detected ?? 0}/5 (timeouts=${benchReport.click_latency?.clicks_timed_out ?? -1})`,
        ],
      );
    }

    const vtTestsPassed = vtList.ok && vtTestsCount > 0 && vtRun.ok;
    const assertions = [
      makeAssertion({
        criterionId: "goal-1",
        step: "[#goal-1] Verify quickmote-media videotoolbox_tests are non-empty and pass",
        target: "quickmoteMedia.videoToolboxTestsPassed",
        matcher: "toEqual",
        expected: "true",
        passed: vtTestsPassed,
        file: "crates/quickmote-media/tests/videotoolbox_tests.rs",
        line: 1,
      }),
    ];
    if (isMacOs) {
      assertions.push(
        makeAssertion({
          criterionId: "goal-1",
          step: "[#goal-1] Run live click-latency-bench (in-process videotoolbox 1280x720@60fps, 5 clicks, --pace-realtime) and verify P50 < 30 ms, P95 < 50 ms, P99 < 80 ms, 0 timeouts, sanitized JSON",
          target: "m4ClickLatencyBench.inProcessVideoToolboxMeetsMvpLatency",
          matcher: "toEqual",
          expected: "true",
          passed: benchRun.ok && benchValid && benchClean,
          file: "crates/quickmote-m2/src/runner.rs",
          line: 332,
        }),
      );
    }

    const goal1Status = !vtTestsPassed
      ? "FAIL"
      : !isMacOs
        ? "UNVERIFIED"
        : assertions.every((a) => a.passed)
          ? "PASS"
          : "FAIL";
    if (goal1Status === "FAIL") {
      findings.push({
        severity: "error",
        rule: "m4/goal-1-in-process-videotoolbox",
        message: `M4 VideoToolbox / click-latency verification failed (vtTests=${vtTestsCount}, vtOk=${vtRun.ok}, benchOk=${benchRun.ok}, benchValid=${benchValid}, p50=${p50Ms}, p95=${p95Ms}, p99=${p99Ms}, clean=${benchClean}).`,
        location: { file: "crates/quickmote-m2/src/runner.rs", line: 332 },
      });
    }
    scenarios.push({
      scenario: "m4-goal-1-in-process-videotoolbox-latency",
      title: "[#goal-1] In-process Apple VideoToolbox tests and < 30 ms P50 / < 50 ms P95 / < 80 ms P99 click-to-display latency verification",
      file: "scripts/proofly/m4-verify.mjs",
      line: 194,
      status: goal1Status,
      attempts: [goal1Status],
      executedAssertions: assertions,
    });
    criteriaRows.push([
      "goal-1",
      goal1Status,
      isMacOs
        ? `vtTests=${vtTestsCount}, p50=${p50Ms ?? "n/a"}ms, p95=${p95Ms ?? "n/a"}ms, p99=${p99Ms ?? "n/a"}ms, timeouts=${benchReport?.click_latency?.clicks_timed_out ?? -1}`
        : `vtTests=${vtTestsCount}, UNVERIFIED on non-macOS (${process.platform}): Apple VideoToolbox requires macOS`,
    ]);
  }

  // ---------------------------------------------------------------------------
  // Goal 2: quickmote-media quality_tests and adaptive_tests listed & passing
  // ---------------------------------------------------------------------------
  {
    const qualityList = runCommand(
      "cargo",
      ["test", "-p", "quickmote-media", "--test", "quality_tests", "--", "--list"],
      cwd,
    );
    const adaptiveList = runCommand(
      "cargo",
      ["test", "-p", "quickmote-media", "--test", "adaptive_tests", "--", "--list"],
      cwd,
    );
    const qualityCount = qualityList.ok ? countListedTests(qualityList.stdout) : 0;
    const adaptiveCount = adaptiveList.ok ? countListedTests(adaptiveList.stdout) : 0;

    const runBoth = runCommand(
      "cargo",
      ["test", "-q", "-p", "quickmote-media", "--test", "quality_tests", "--test", "adaptive_tests"],
      cwd,
    );

    const assertions = [
      makeAssertion({
        criterionId: "goal-2",
        step: "[#goal-2] Verify quickmote-media quality_tests and adaptive_tests have non-empty test counts",
        target: "quickmoteMedia.qualityAndAdaptiveTestCountsPositive",
        matcher: "toEqual",
        expected: "true",
        passed: qualityList.ok && adaptiveList.ok && qualityCount > 0 && adaptiveCount > 0,
        file: "crates/quickmote-media/tests/quality_tests.rs",
        line: 1,
      }),
      makeAssertion({
        criterionId: "goal-2",
        step: "[#goal-2] Verify quickmote-media quality_tests and adaptive_tests pass",
        target: "quickmoteMedia.qualityAndAdaptiveTestsPassed",
        matcher: "toEqual",
        expected: "true",
        passed: runBoth.ok,
        file: "crates/quickmote-media/tests/adaptive_tests.rs",
        line: 1,
      }),
    ];

    const passed = assertions.every((a) => a.passed);
    if (!passed) {
      findings.push({
        severity: "error",
        rule: "m4/goal-2-quality-adaptive",
        message: `quickmote-media quality/adaptive verification failed (qualityTests=${qualityCount}, adaptiveTests=${adaptiveCount}, runOk=${runBoth.ok}).`,
        location: { file: "crates/quickmote-media/tests/quality_tests.rs", line: 1 },
      });
    }
    scenarios.push({
      scenario: "m4-goal-2-quality-and-adaptive-tests",
      title: "[#goal-2] quickmote-media objective quality, text sharpness, adaptive bitrate, and FPS accounting tests",
      file: "scripts/proofly/m4-verify.mjs",
      line: 300,
      status: passed ? "PASS" : "FAIL",
      attempts: [passed ? "PASS" : "FAIL"],
      executedAssertions: assertions,
    });
    criteriaRows.push([
      "goal-2",
      passed ? "PASS" : "FAIL",
      `qualityTests=${qualityCount}, adaptiveTests=${adaptiveCount}, passed=${runBoth.ok}`,
    ]);
  }

  // ---------------------------------------------------------------------------
  // Goal 3: quickmote-transport impairment_tests + live m4-matrix-bench verification
  // ---------------------------------------------------------------------------
  {
    const impList = runCommand(
      "cargo",
      ["test", "-p", "quickmote-transport", "--test", "impairment_tests", "--", "--list"],
      cwd,
    );
    const impCount = impList.ok ? countListedTests(impList.stdout) : 0;
    const impRun = runCommand(
      "cargo",
      ["test", "-q", "-p", "quickmote-transport", "--test", "impairment_tests"],
      cwd,
    );

    const matrixCodec = process.platform === "darwin" ? "videotoolbox" : "fake";
    const matrixWidth = process.platform === "darwin" ? "640" : "320";
    const matrixHeight = process.platform === "darwin" ? "360" : "180";
    const matrixRun = runCommand(
      "cargo",
      [
        "run",
        "-q",
        "-p",
        "quickmote-m2",
        "--",
        "m4-matrix-bench",
        "--encoder",
        matrixCodec,
        "--decoder",
        matrixCodec,
        "--width",
        matrixWidth,
        "--height",
        matrixHeight,
        "--fps",
        "60",
        "--clicks",
        "4",
        "--json",
      ],
      cwd,
    );

    let matrixReport = null;
    let matrixValid = false;
    let matrixClean = false;

    if (matrixRun.ok) {
      try {
        matrixReport = JSON.parse(matrixRun.stdout);
        const cb = matrixReport?.clean_baseline;
        const pl = matrixReport?.packet_loss_isolated;
        const rb = matrixReport?.reduced_bandwidth_isolated;
        const bt = matrixReport?.concurrent_bulk_transfer;

        matrixValid =
          matrixReport?.schema_version === 1 &&
          matrixReport?.mode === "m4-matrix-bench" &&
          cb?.motion_mode_entered === true &&
          cb?.still_sharpness_restored === true &&
          cb?.sharp_refresh_requested === true &&
          pl?.fec_recovered_frames > 0 &&
          pl?.fec_dropped_frames === 0 &&
          rb?.datagrams_dropped === 0 &&
          rb?.frame_rate_accounting?.unintended_drop_rate_pct === 0 &&
          bt?.input_events_lost === 0 &&
          bt?.throttle_events > 0;
        matrixClean = findSensitiveData(matrixRun.stdout).length === 0;
      } catch {
        matrixValid = false;
      }
    }

    if (matrixReport) {
      benchmarkRows.push(
        [
          "matrix_fec_recovered_dropped",
          `${matrixReport.packet_loss_isolated?.fec_recovered_frames ?? 0} / ${matrixReport.packet_loss_isolated?.fec_dropped_frames ?? -1}`,
        ],
        [
          "matrix_bw_drops_unintended_pct",
          `${matrixReport.reduced_bandwidth_isolated?.datagrams_dropped ?? -1} / ${matrixReport.reduced_bandwidth_isolated?.frame_rate_accounting?.unintended_drop_rate_pct ?? -1}%`,
        ],
        [
          "matrix_bulk_lost_throttle_events",
          `lost=${matrixReport.concurrent_bulk_transfer?.input_events_lost ?? -1}, throttleEvents=${matrixReport.concurrent_bulk_transfer?.throttle_events ?? 0}`,
        ],
      );
    }

    const assertions = [
      makeAssertion({
        criterionId: "goal-3",
        step: "[#goal-3] Verify quickmote-transport impairment_tests are non-empty and pass",
        target: "quickmoteTransport.impairmentTestsPassed",
        matcher: "toEqual",
        expected: "true",
        passed: impList.ok && impCount > 0 && impRun.ok,
        file: "crates/quickmote-transport/tests/impairment_tests.rs",
        line: 1,
      }),
      makeAssertion({
        criterionId: "goal-3",
        step: "[#goal-3] Run live m4-matrix-bench and verify FEC recovery (0 dropped), isolated bandwidth (0 datagrams dropped, 0% unintended drop rate), and concurrent bulk (0 input lost, throttle_events > 0)",
        target: "m4MatrixBench.allFourIsolatedScenariosPassed",
        matcher: "toEqual",
        expected: "true",
        passed: matrixRun.ok && matrixValid && matrixClean,
        file: "crates/quickmote-m2/src/m4_bench.rs",
        line: 1,
      }),
    ];

    const passed = assertions.every((a) => a.passed);
    if (!passed) {
      findings.push({
        severity: "error",
        rule: "m4/goal-3-impairment-and-matrix",
        message: `M4 impairment/matrix verification failed (impCount=${impCount}, impOk=${impRun.ok}, matrixOk=${matrixRun.ok}, matrixValid=${matrixValid}, clean=${matrixClean}).`,
        location: { file: "crates/quickmote-m2/src/m4_bench.rs", line: 1 },
      });
    }
    scenarios.push({
      scenario: "m4-goal-3-impairment-and-matrix-bench",
      title: "[#goal-3] Isolated packet-loss/FEC, reduced-bandwidth pacing/FPS accounting, and concurrent bulk transfer verification",
      file: "scripts/proofly/m4-verify.mjs",
      line: 365,
      status: passed ? "PASS" : "FAIL",
      attempts: [passed ? "PASS" : "FAIL"],
      executedAssertions: assertions,
    });
    criteriaRows.push([
      "goal-3",
      passed ? "PASS" : "FAIL",
      `impTests=${impCount}, fecDrop=${matrixReport?.packet_loss_isolated?.fec_dropped_frames ?? -1}, bwDrop=${matrixReport?.reduced_bandwidth_isolated?.datagrams_dropped ?? -1}, inputLost=${matrixReport?.concurrent_bulk_transfer?.input_events_lost ?? -1}`,
    ]);
  }

  // ---------------------------------------------------------------------------
  // Goal 4: m4_bench_tests + live compare-rustdesk + rustdesk-latency-bench.py
  // ---------------------------------------------------------------------------
  {
    const benchTestsList = runCommand(
      "cargo",
      ["test", "-p", "quickmote-m2", "--test", "m4_bench_tests", "--", "--list"],
      cwd,
    );
    const benchTestsCount = benchTestsList.ok ? countListedTests(benchTestsList.stdout) : 0;
    const benchTestsRun = runCommand(
      "cargo",
      ["test", "-q", "-p", "quickmote-m2", "--test", "m4_bench_tests"],
      cwd,
    );

    const templateRun = runCommand(
      "cargo",
      ["run", "-q", "-p", "quickmote-m2", "--", "compare-rustdesk", "--template"],
      cwd,
    );
    let templateValid = false;
    let compareEvalValid = false;
    let compareClean = false;

    const workTmp = mkdtempSync(join(tmpdir(), "quickmote-m4-verify-"));
    try {
      if (templateRun.ok) {
        try {
          const tpl = JSON.parse(templateRun.stdout);
          templateValid =
            tpl?.schema_version === 1 &&
            typeof tpl?.config?.width === "number" &&
            typeof tpl?.p50_ms === "number" &&
            findSensitiveData(templateRun.stdout).length === 0;
        } catch {
          templateValid = false;
        }
      }

      if (templateValid) {
        const rdPath = join(workTmp, "rd.json");
        const qmPassPath = join(workTmp, "qm-pass.json");
        const qmNoQualPath = join(workTmp, "qm-noqual.json");
        const qmRelOnlyPath = join(workTmp, "qm-relonly.json");
        const rdRelOnlyPath = join(workTmp, "rd-relonly.json");

        const rdObj = JSON.parse(templateRun.stdout);
        rdObj.config.width = 1280;
        rdObj.config.height = 720;
        rdObj.config.fps = 60;
        rdObj.config.network_path = "tailscale-direct";
        rdObj.p50_ms = 50.0;
        rdObj.p95_ms = 70.0;
        rdObj.p99_ms = 90.0;
        writeFileSync(rdPath, JSON.stringify(rdObj, null, 2));

        const qmPassObj = {
          schema_version: 1,
          mode: "m4-matrix-bench",
          width: 1280,
          height: 720,
          target_fps: 60,
          network_path: "tailscale-direct",
          clean_baseline: {
            click_latency: {
              longest_freeze_ms: 22.0,
              latency_ms: { p50_ms: 18.0, p95_ms: 24.0, p99_ms: 30.0 },
            },
            quality: rdObj.quality,
          },
        };
        writeFileSync(qmPassPath, JSON.stringify(qmPassObj, null, 2));

        const qmNoQualObj = {
          schema_version: 1,
          mode: "click-latency-bench-remote",
          width: 1280,
          height: 720,
          target_fps: 60,
          network_path: "tailscale-direct",
          click_latency: {
            longest_freeze_ms: 22.0,
            latency_ms: { p50_ms: 18.0, p95_ms: 24.0, p99_ms: 30.0 },
          },
        };
        writeFileSync(qmNoQualPath, JSON.stringify(qmNoQualObj, null, 2));

        const rdRelOnly = structuredClone(rdObj);
        rdRelOnly.p50_ms = 80.0;
        rdRelOnly.p95_ms = 110.0;
        rdRelOnly.p99_ms = 140.0;
        writeFileSync(rdRelOnlyPath, JSON.stringify(rdRelOnly, null, 2));

        const qmRelOnly = structuredClone(qmPassObj);
        qmRelOnly.clean_baseline.click_latency.latency_ms.p50_ms = 40.0;
        qmRelOnly.clean_baseline.click_latency.latency_ms.p95_ms = 48.0;
        qmRelOnly.clean_baseline.click_latency.latency_ms.p99_ms = 60.0;
        writeFileSync(qmRelOnlyPath, JSON.stringify(qmRelOnly, null, 2));

        const runCmp = (qmFile, rdFile) =>
          runCommand(
            "cargo",
            [
              "run",
              "-q",
              "-p",
              "quickmote-m2",
              "--",
              "compare-rustdesk",
              "--quickmote",
              qmFile,
              "--rustdesk",
              rdFile,
              "--json",
            ],
            cwd,
          );

        const cmpPass = runCmp(qmPassPath, rdPath);
        const cmpNoQual = runCmp(qmNoQualPath, rdPath);
        const cmpRelOnly = runCmp(qmRelOnlyPath, rdRelOnlyPath);
        if (cmpPass.ok && cmpNoQual.ok && cmpRelOnly.ok) {
          try {
            const passRep = JSON.parse(cmpPass.stdout);
            const noQualRep = JSON.parse(cmpNoQual.stdout);
            const relOnlyRep = JSON.parse(cmpRelOnly.stdout);
            compareEvalValid =
              passRep?.conditions_identical === true &&
              passRep?.meets_relative_half_target === true &&
              passRep?.meets_all_latency_targets === true &&
              passRep?.quality_comparable === true &&
              typeof passRep?.longest_freeze_delta_ms === "number" &&
              passRep?.verdict === "PASS" &&
              noQualRep?.verdict === "LATENCY_PASS_QUALITY_UNVERIFIED" &&
              relOnlyRep?.meets_relative_half_target === true &&
              relOnlyRep?.meets_absolute_p50_target === false &&
              relOnlyRep?.verdict === "RELATIVE_ONLY_MISSES_ABSOLUTE";
            compareClean =
              findSensitiveData(cmpPass.stdout).length === 0 &&
              findSensitiveData(cmpNoQual.stdout).length === 0 &&
              findSensitiveData(cmpRelOnly.stdout).length === 0;
          } catch {
            compareEvalValid = false;
          }
        }
      }

      const helperPath = join(cwd, "scripts/rustdesk-latency-bench.py");
      const helperExists = existsSync(helperPath);
      const pyCompile = helperExists
        ? runCommand("python3", ["-m", "py_compile", helperPath], cwd, {
            PYTHONPYCACHEPREFIX: join(workTmp, "pycache"),
          })
        : { ok: false };
      const pySelfTest = helperExists
        ? runCommand("python3", [helperPath, "--self-test"], cwd)
        : { ok: false, stdout: "" };
      let pySelfTestPass = false;
      if (pySelfTest.ok) {
        try {
          const parsed = JSON.parse(pySelfTest.stdout);
          pySelfTestPass =
            parsed?.status === "PASS" &&
            findSensitiveData(readTextIfExists(helperPath)).length === 0;
        } catch {
          pySelfTestPass = false;
        }
      }

      const assertions = [
        makeAssertion({
          criterionId: "goal-4",
          step: "[#goal-4] Verify quickmote-m2 m4_bench_tests are non-empty and pass",
          target: "quickmoteM2.m4BenchTestsPassed",
          matcher: "toEqual",
          expected: "true",
          passed: benchTestsList.ok && benchTestsCount > 0 && benchTestsRun.ok,
          file: "crates/quickmote-m2/tests/m4_bench_tests.rs",
          line: 1,
        }),
        makeAssertion({
          criterionId: "goal-4",
          step: "[#goal-4] Verify live compare-rustdesk --template and comparison evaluation return valid sanitized JSON with verdict PASS",
          target: "compareRustDesk.templateAndEvalPassed",
          matcher: "toEqual",
          expected: "true",
          passed: templateValid && compareEvalValid && compareClean,
          file: "crates/quickmote-m2/src/m4_bench.rs",
          line: 1,
        }),
        makeAssertion({
          criterionId: "goal-4",
          step: "[#goal-4] Verify scripts/rustdesk-latency-bench.py passes python3 -m py_compile and --self-test without private data",
          target: "rustdeskHelperScript.pyCompileAndSelfTestPassed",
          matcher: "toEqual",
          expected: "true",
          passed: helperExists && pyCompile.ok && pySelfTestPass,
          file: "scripts/rustdesk-latency-bench.py",
          line: 1,
        }),
      ];

      const passed = assertions.every((a) => a.passed);
      if (!passed) {
        findings.push({
          severity: "error",
          rule: "m4/goal-4-compare-rustdesk",
          message: `M4 RustDesk comparison verification failed (m4Tests=${benchTestsCount}, testsOk=${benchTestsRun.ok}, template=${templateValid}, eval=${compareEvalValid}, pyCompile=${pyCompile.ok}, pySelfTest=${pySelfTestPass}).`,
          location: { file: "crates/quickmote-m2/tests/m4_bench_tests.rs", line: 1 },
        });
      }
      scenarios.push({
        scenario: "m4-goal-4-rustdesk-comparison-and-helper",
        title: "[#goal-4] quickmote-m2 m4_bench_tests, compare-rustdesk template/evaluator, and Python RustDesk helper",
        file: "scripts/proofly/m4-verify.mjs",
        line: 485,
        status: passed ? "PASS" : "FAIL",
        attempts: [passed ? "PASS" : "FAIL"],
        executedAssertions: assertions,
      });
      criteriaRows.push([
        "goal-4",
        passed ? "PASS" : "FAIL",
        `m4Tests=${benchTestsCount}, template=${templateValid}, eval=${compareEvalValid}, pyCompile=${pyCompile.ok}, pySelfTest=${pySelfTestPass}`,
      ]);
    } finally {
      rmSync(workTmp, { recursive: true, force: true });
    }
  }

  // ---------------------------------------------------------------------------
  // Goal 5: M4 docs, concise README (<= 120 lines), AGENTS.md, and Gate hygiene
  // ---------------------------------------------------------------------------
  {
    const docExists = existsSync(m4DocPath) && m4DocText.length > 300;
    const docCoversM4 =
      m4DocText.includes("182.416") &&
      m4DocText.includes("m4-matrix-bench") &&
      m4DocText.includes("compare-rustdesk") &&
      m4DocText.includes("rustdesk-latency-bench.py") &&
      m4DocText.includes("UNVERIFIED") &&
      m4DocText.includes("<ubuntu-host>") &&
      m4DocText.includes("<mac-host>");
    const docClean = findSensitiveData(m4DocText).length === 0;

    const readmeLines = readmeText === "" ? 0 : readmeText.split(/\r?\n/).length;
    const readmeValid =
      readmeLines > 20 &&
      readmeLines <= 120 &&
      readmeText.includes("docs/m0-feasibility.md") &&
      readmeText.includes("docs/m1-capture-encode.md") &&
      readmeText.includes("docs/m2-quic-video.md") &&
      readmeText.includes("docs/m3-input-control.md") &&
      readmeText.includes("docs/m4-optimization-comparison.md") &&
      findSensitiveData(readmeText).length === 0;

    const agentsMentionsM4 = agentsText.includes("m4-verify");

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
        "m0-verify",
        "m1-verify",
        "m2-verify",
        "m3-verify",
        "m4-verify",
      ].every((id) => localChecks[id]?.mode === "blocking");
    } catch {
      gateConfigured = false;
    }

    const assertions = [
      makeAssertion({
        criterionId: "goal-5",
        step: "[#goal-5] Verify docs/m4-optimization-comparison.md, concise README.md (<= 120 lines), and AGENTS.md (m4-verify) with honest UNVERIFIED gaps and zero private data",
        target: "m4DocsReadmeAndAgents.completeAndSanitized",
        matcher: "toEqual",
        expected: "true",
        passed: docExists && docCoversM4 && docClean && readmeValid && agentsMentionsM4,
        file: "docs/m4-optimization-comparison.md",
        line: 1,
      }),
      makeAssertion({
        criterionId: "goal-5",
        step: "[#goal-5] Verify zero repository hygiene violations and all core + M0-M4 Gate checks are blocking",
        target: "prooflyGate.hygieneCleanAndM4Blocking",
        matcher: "toEqual",
        expected: "true",
        passed: trackedRun.ok && violationCount === 0 && gateConfigured,
        file: "proofly.config.json",
        line: 1,
      }),
    ];

    const passed = assertions.every((a) => a.passed);
    if (!passed) {
      findings.push({
        severity: "error",
        rule: "m4/goal-5-docs-and-gate",
        message: `M4 docs/Gate verification failed (docExists=${docExists}, docCoversM4=${docCoversM4}, docClean=${docClean}, readmeLines=${readmeLines}, readmeValid=${readmeValid}, agentsM4=${agentsMentionsM4}, violations=${violationCount}, gateConfigured=${gateConfigured}).`,
        location: { file: "docs/m4-optimization-comparison.md", line: 1 },
      });
    }
    scenarios.push({
      scenario: "m4-goal-5-docs-hygiene-and-gate",
      title: "[#goal-5] M4 documentation, concise README (<= 120 lines), AGENTS.md, Proofly m4-verify Gate config, and zero private data",
      file: "scripts/proofly/m4-verify.mjs",
      line: 635,
      status: passed ? "PASS" : "FAIL",
      attempts: [passed ? "PASS" : "FAIL"],
      executedAssertions: assertions,
    });
    criteriaRows.push([
      "goal-5",
      passed ? "PASS" : "FAIL",
      `docCoversM4=${docCoversM4}, readmeLines=${readmeLines}, agentsM4=${agentsMentionsM4}, violations=${violationCount}, gateBlocking=${gateConfigured}`,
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
        join(context.evidenceDir, "m4-benchmark.json"),
        `${JSON.stringify(benchmarkTable, null, 2)}\n`,
      );
      evidence.push({
        id: "m4-benchmark-table",
        kind: "table",
        path: "m4-benchmark.json",
        title: "M4 Local VideoToolbox & Matrix Telemetry",
      });
    }

    const criteriaTable = {
      columns: ["Criterion", "Status", "Observed Details"],
      rows: criteriaRows,
    };
    writeFileSync(
      join(context.evidenceDir, "m4-criteria.json"),
      `${JSON.stringify(criteriaTable, null, 2)}\n`,
    );
    evidence.push({
      id: "m4-criteria-table",
      kind: "table",
      path: "m4-criteria.json",
      title: "M4 Verification Criteria",
    });

    const logBody = [
      "Quickmote Milestone M4 Runtime Verification",
      ...criteriaRows.map(([id, status, details]) => `  ${status.padEnd(4)} ${id}: ${details}`),
    ].join("\n");
    writeFileSync(join(context.evidenceDir, "m4-verify.log"), `${logBody}\n`);
    evidence.push({
      id: "m4-verify-log",
      kind: "log",
      path: "m4-verify.log",
      title: "M4 Verification Log",
    });
  }

  const passedCount = scenarios.filter((s) => s.status === "PASS").length;
  const unverifiedCount = scenarios.filter((s) => s.status === "UNVERIFIED").length;
  if (findings.length === 0 && unverifiedCount === 0) {
    emit({
      status: "PASS",
      summary: `Verified ${passedCount}/${scenarios.length} M4 runtime criteria.`,
      findings: [],
      evidence,
      scenarios,
    });
    return;
  }

  if (findings.length === 0 && unverifiedCount > 0) {
    emit({
      status: "UNVERIFIED",
      reason: `${unverifiedCount} M4 runtime criterion requires macOS Apple VideoToolbox (${passedCount}/${scenarios.length} passed on ${process.platform}).`,
      summary: `Verified ${passedCount}/${scenarios.length} M4 criteria (${unverifiedCount} UNVERIFIED on ${process.platform}).`,
      findings: [],
      evidence,
      scenarios,
    });
    return;
  }

  emit({
    status: "FAIL",
    summary: `${findings.length} M4 runtime verification ${findings.length === 1 ? "criterion" : "criteria"} failed (${passedCount}/${scenarios.length} passed).`,
    findings,
    evidence,
    scenarios,
  });
}

function emit(output) {
  process.stdout.write(`${JSON.stringify(output)}\n`);
}

await main();

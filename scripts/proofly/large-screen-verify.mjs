#!/usr/bin/env node
/**
 * Proofly Command Check (JSON protocol): runtime verification for 5120x1440 large-screen streaming.
 *
 * Verifies the four large-screen Change Goal criteria (goal-6..goal-9):
 * - goal-6: Large-frame 5120x1440 QUIC transport (quic_session_tests, video_datagram_tests,
 *           h264_tests) eliminating millisecond timer-wheel stalls while preserving Tailscale
 *           1200-byte MTU and zero-drop FEC recovery.
 * - goal-7: Hardware HEVC with pooled IOSurface VideoToolbox (videotoolbox_tests + live release
 *           5120x1440 loopback-bench >= 60 FPS and click-latency-bench meeting MVP <30/<50/<80 ms
 *           targets on macOS; honestly UNVERIFIED on non-macOS).
 * - goal-8: Large-screen quality/motion metrics, headless/pipe HEVC sinks, Linux Wayland HEVC
 *           pipeline tests, and native macOS Swift viewer HEVC decode tests.
 * - goal-9: English before/after 5120x1440 benchmark doc, AGENTS.md, concise README.md,
 *           blocking Gate registration, and zero repository hygiene violations.
 */

import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const EXCLUDED_LOCAL_DOCS = new Set(["REQUIREMENTS.md", "IMPLEMENTATION_PROMPT.md"]);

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

async function main() {
  const context = await readStdin();
  const cwd = process.cwd();
  const findings = [];
  const scenarios = [];
  const criteriaRows = [];
  const benchmarkRows = [];
  const isMacOs = process.platform === "darwin";

  // ---------------------------------------------------------------------------
  // Goal 1: Large-frame 5120x1440 QUIC transport, FEC & Annex-B tests
  // ---------------------------------------------------------------------------
  {
    const h264Run = runCommand(
      "cargo",
      ["test", "-q", "-p", "quickmote-media", "--test", "h264_tests", "hevc_annex_b"],
      cwd,
    );
    const protoRun = runCommand(
      "cargo",
      ["test", "-q", "-p", "quickmote-protocol", "--test", "video_datagram_tests"],
      cwd,
    );
    const quicRun = runCommand(
      "cargo",
      [
        "test",
        "-q",
        "-p",
        "quickmote-transport",
        "--test",
        "quic_session_tests",
        "large_ultrawide_frames_stream_cleanly_over_tailscale_safe_quic_with_fec",
      ],
      cwd,
    );
    const mtuRun = runCommand(
      "cargo",
      [
        "test",
        "-q",
        "-p",
        "quickmote-transport",
        "--test",
        "quic_session_tests",
        "tailscale_safe_mtu_and_paced_large_keyframe_delivery",
      ],
      cwd,
    );

    const assertions = [
      makeAssertion({
        criterionId: "goal-6",
        step: "[#goal-6] Verify HEVC/H.264 Annex-B parser and protocol FEC datagram suites pass",
        target: "protocolAndMedia.hevcAndFecTestsPassed",
        matcher: "toEqual",
        expected: "true",
        passed: h264Run.ok && protoRun.ok,
        file: "crates/quickmote-protocol/src/video_datagram.rs",
        line: 1,
      }),
      makeAssertion({
        criterionId: "goal-6",
        step: "[#goal-6] Verify 5120x1440 large-frame QUIC streaming preserves Tailscale 1200-byte MTU and zero-drop FEC recovery",
        target: "quicTransport.ultrawideMtuAndFecTestsPassed",
        matcher: "toEqual",
        expected: "true",
        passed: quicRun.ok && mtuRun.ok,
        file: "crates/quickmote-transport/tests/quic_session_tests.rs",
        line: 831,
      }),
    ];

    const passed = assertions.every((a) => a.passed);
    if (!passed) {
      findings.push({
        severity: "error",
        rule: "large-screen/goal-6-quic-transport",
        message: `Large-screen QUIC/FEC verification failed (h264Ok=${h264Run.ok}, protoOk=${protoRun.ok}, ultrawideQuicOk=${quicRun.ok}, mtuOk=${mtuRun.ok}).`,
        location: { file: "crates/quickmote-transport/src/session.rs", line: 1 },
      });
    }
    scenarios.push({
      scenario: "large-screen-goal-6-quic-fec-transport",
      title: "[#goal-6] Large-frame 5120x1440 QUIC pacing, Tailscale 1200-byte MTU, and FEC recovery",
      file: "scripts/proofly/large-screen-verify.mjs",
      line: 155,
      status: passed ? "PASS" : "FAIL",
      attempts: [passed ? "PASS" : "FAIL"],
      executedAssertions: assertions,
    });
    criteriaRows.push([
      "goal-6",
      passed ? "PASS" : "FAIL",
      `h264=${h264Run.ok}, protoFec=${protoRun.ok}, quicUltrawide=${quicRun.ok}, tailscaleMtu=${mtuRun.ok}`,
    ]);
  }

  // ---------------------------------------------------------------------------
  // Goal 2: Hardware HEVC VideoToolbox 5120x1440 >= 60 FPS & MVP click latency
  // ---------------------------------------------------------------------------
  {
    const vtRun = runCommand(
      "cargo",
      ["test", "-q", "-p", "quickmote-media", "--test", "videotoolbox_tests"],
      cwd,
    );

    let buildOk = false;
    let loopbackOk = false;
    let loopbackValid = false;
    let loopbackClean = false;
    let clickOk = false;
    let clickValid = false;
    let clickClean = false;
    let achievedFps = null;
    let encodeP50 = null;
    let decodeP50 = null;
    let clickP50 = null;
    let clickP95 = null;
    let clickP99 = null;
    let longestFreeze = null;

    if (isMacOs) {
      const buildRun = runCommand("cargo", ["build", "--release", "-q", "-p", "quickmote-m2"], cwd);
      buildOk = buildRun.ok;
      const binPath = join(cwd, "target/release/quickmote-m2");

      if (buildOk && existsSync(binPath)) {
        const lbRun = runCommand(
          binPath,
          [
            "loopback-bench",
            "--width",
            "5120",
            "--height",
            "1440",
            "--fps",
            "60",
            "--frames",
            "30",
            "--encoder",
            "auto",
            "--decoder",
            "auto",
            "--json",
          ],
          cwd,
        );
        loopbackOk = lbRun.ok;
        if (lbRun.ok) {
          try {
            const lb = JSON.parse(lbRun.stdout);
            achievedFps = lb?.metrics?.achieved_fps;
            encodeP50 = lb?.metrics?.encode_ms?.p50_ms;
            decodeP50 = lb?.metrics?.decode_ms?.p50_ms;
            loopbackValid =
              lb?.schema_version === 1 &&
              lb?.width === 5120 &&
              lb?.height === 1440 &&
              lb?.codec === "hevc" &&
              lb?.encoder_hardware_accelerated === true &&
              lb?.decoder_hardware_accelerated === true &&
              lb?.metrics?.frames_decoded === 30 &&
              lb?.metrics?.frames_dropped_total === 0 &&
              isFiniteNonNegativeNumber(achievedFps) &&
              achievedFps >= 60.0;
            loopbackClean = findSensitiveData(lbRun.stdout).length === 0;
          } catch {
            loopbackValid = false;
          }
        }

        const clkRun = runCommand(
          binPath,
          [
            "click-latency-bench",
            "--width",
            "5120",
            "--height",
            "1440",
            "--fps",
            "60",
            "--clicks",
            "5",
            "--encoder",
            "auto",
            "--decoder",
            "auto",
            "--pace-realtime",
            "--json",
          ],
          cwd,
        );
        clickOk = clkRun.ok;
        if (clkRun.ok) {
          try {
            const clk = JSON.parse(clkRun.stdout);
            clickP50 = clk?.click_latency?.latency_ms?.p50_ms;
            clickP95 = clk?.click_latency?.latency_ms?.p95_ms;
            clickP99 = clk?.click_latency?.latency_ms?.p99_ms;
            longestFreeze = clk?.click_latency?.longest_freeze_ms;
            clickValid =
              clk?.schema_version === 1 &&
              clk?.width === 5120 &&
              clk?.height === 1440 &&
              clk?.codec === "hevc" &&
              clk?.encoder_hardware_accelerated === true &&
              clk?.decoder_hardware_accelerated === true &&
              clk?.click_latency?.clicks_detected === 5 &&
              clk?.click_latency?.clicks_timed_out === 0 &&
              isFiniteNonNegativeNumber(clickP50) &&
              isFiniteNonNegativeNumber(clickP95) &&
              isFiniteNonNegativeNumber(clickP99) &&
              clickP50 < 30.0 &&
              clickP95 < 50.0 &&
              clickP99 < 80.0 &&
              clk?.click_latency?.mvp_targets?.meets_all === true;
            clickClean = findSensitiveData(clkRun.stdout).length === 0;
          } catch {
            clickValid = false;
          }
        }
      }
    }

    if (isMacOs) {
      benchmarkRows.push(
        ["5120x1440_loopback_fps", `${achievedFps ?? "n/a"} FPS (before: 33.835 FPS)`],
        ["5120x1440_encode_p50_ms", `${encodeP50 ?? "n/a"} ms (before: 21.007 ms)`],
        ["5120x1440_decode_p50_ms", `${decodeP50 ?? "n/a"} ms (before: 5.019 ms)`],
        [
          "5120x1440_click_p50_p95_p99_ms",
          `${clickP50 ?? "n/a"} / ${clickP95 ?? "n/a"} / ${clickP99 ?? "n/a"} ms (before: 58.770 / 120.596 / 120.596 ms)`,
        ],
        ["5120x1440_longest_freeze_ms", `${longestFreeze ?? "n/a"} ms (before: 88.456 ms)`],
      );
    }

    const assertions = [
      makeAssertion({
        criterionId: "goal-7",
        step: "[#goal-7] Verify quickmote-media videotoolbox_tests including 5120x1440 hardware HEVC roundtrip pass",
        target: "videoToolbox.hevc5120TestsPassed",
        matcher: "toEqual",
        expected: "true",
        passed: vtRun.ok,
        file: "crates/quickmote-media/tests/videotoolbox_tests.rs",
        line: 1,
      }),
    ];
    if (isMacOs) {
      assertions.push(
        makeAssertion({
          criterionId: "goal-7",
          step: "[#goal-7] Verify live release 5120x1440 loopback-bench runs hardware HEVC at >= 60 FPS with 0 dropped frames",
          target: "loopback5120.hardwareHevcMeets60Fps",
          matcher: "toEqual",
          expected: "true",
          passed: buildOk && loopbackOk && loopbackValid && loopbackClean,
          file: "crates/quickmote-m2/src/runner.rs",
          line: 1,
        }),
        makeAssertion({
          criterionId: "goal-7",
          step: "[#goal-7] Verify live release 5120x1440 click-latency-bench (--pace-realtime) passes MVP <30/<50/<80 ms targets",
          target: "clickLatency5120.hardwareHevcMeetsMvpTargets",
          matcher: "toEqual",
          expected: "true",
          passed: buildOk && clickOk && clickValid && clickClean,
          file: "crates/quickmote-m2/src/runner.rs",
          line: 1,
        }),
      );
    }

    const status = !vtRun.ok
      ? "FAIL"
      : !isMacOs
        ? "UNVERIFIED"
        : assertions.every((a) => a.passed)
          ? "PASS"
          : "FAIL";
    if (status === "FAIL") {
      findings.push({
        severity: "error",
        rule: "large-screen/goal-7-hardware-hevc-5120",
        message: `5120x1440 hardware HEVC verification failed (vtOk=${vtRun.ok}, buildOk=${buildOk}, loopbackOk=${loopbackOk}, loopbackValid=${loopbackValid}, fps=${achievedFps}, clickOk=${clickOk}, clickValid=${clickValid}, p50=${clickP50}, p95=${clickP95}).`,
        location: { file: "crates/quickmote-media/src/videotoolbox.rs", line: 1 },
      });
    }
    scenarios.push({
      scenario: "large-screen-goal-7-hardware-hevc-5120x1440",
      title: "[#goal-7] Hardware HEVC VideoToolbox at 5120x1440 (>= 60 FPS loopback and MVP click latency)",
      file: "scripts/proofly/large-screen-verify.mjs",
      line: 235,
      status,
      attempts: [status],
      executedAssertions: assertions,
    });
    criteriaRows.push([
      "goal-7",
      status,
      isMacOs
        ? `fps=${achievedFps ?? "n/a"}, encodeP50=${encodeP50 ?? "n/a"}ms, decodeP50=${decodeP50 ?? "n/a"}ms, clickP50=${clickP50 ?? "n/a"}ms, clickP95=${clickP95 ?? "n/a"}ms`
        : `vtTests=${vtRun.ok}, UNVERIFIED on non-macOS (${process.platform})`,
    ]);
  }

  // ---------------------------------------------------------------------------
  // Goal 3: quality/motion, sinks, Wayland HEVC pipeline, and Swift viewer HEVC
  // ---------------------------------------------------------------------------
  {
    const qualityRun = runCommand(
      "cargo",
      ["test", "-q", "-p", "quickmote-media", "--test", "quality_tests"],
      cwd,
    );
    const sinkRun = runCommand(
      "cargo",
      ["test", "-q", "-p", "quickmote-m2", "--test", "sink_tests"],
      cwd,
    );
    const waylandRun = runCommand(
      "cargo",
      ["test", "-q", "-p", "quickmote-capture", "--test", "wayland_encoded"],
      cwd,
    );
    const swiftRun = isMacOs
      ? runCommand(
          "swift",
          [
            "test",
            "--package-path",
            "apps/macos-viewer",
            "--filter",
            "testQM2HHevcFlagRoundTripAt5120x1440|testHardwareHevc5120x1440DecodeSurfaceProducesIOSurface",
          ],
          cwd,
        )
      : { ok: true };

    const assertions = [
      makeAssertion({
        criterionId: "goal-8",
        step: "[#goal-8] Verify optimized quality/motion metrics, headless/pipe HEVC sinks, and Wayland HEVC capture TDD suites pass",
        target: "rustLargeScreenSuites.qualitySinkAndWaylandHevcPassed",
        matcher: "toEqual",
        expected: "true",
        passed: qualityRun.ok && sinkRun.ok && waylandRun.ok,
        file: "crates/quickmote-capture/tests/wayland_encoded.rs",
        line: 1,
      }),
    ];
    if (isMacOs) {
      assertions.push(
        makeAssertion({
          criterionId: "goal-8",
          step: "[#goal-8] Verify native macOS Swift viewer QM2H HEVC flag and 5120x1440 hardware IOSurface decode tests pass",
          target: "macosViewer.hevc5120SwiftTestsPassed",
          matcher: "toEqual",
          expected: "true",
          passed: swiftRun.ok,
          file: "apps/macos-viewer/Tests/QuickmoteViewerTests/VideoToolboxDecoderTests.swift",
          line: 1,
        }),
      );
    }

    const passed = assertions.every((a) => a.passed);
    if (!passed) {
      findings.push({
        severity: "error",
        rule: "large-screen/goal-8-quality-wayland-swift",
        message: `Large-screen quality/sink/Wayland/Swift verification failed (quality=${qualityRun.ok}, sink=${sinkRun.ok}, wayland=${waylandRun.ok}, swift=${swiftRun.ok}).`,
        location: { file: "apps/macos-viewer/Sources/QuickmoteViewerCore/VideoToolboxDecoder.swift", line: 1 },
      });
    }
    scenarios.push({
      scenario: "large-screen-goal-8-quality-wayland-and-swift-hevc",
      title: "[#goal-8] Quality/motion metrics, HEVC pipe sink, Linux Wayland HEVC pipeline, and macOS Swift viewer HEVC decode",
      file: "scripts/proofly/large-screen-verify.mjs",
      line: 385,
      status: passed ? "PASS" : "FAIL",
      attempts: [passed ? "PASS" : "FAIL"],
      executedAssertions: assertions,
    });
    criteriaRows.push([
      "goal-8",
      passed ? "PASS" : "FAIL",
      `quality=${qualityRun.ok}, sink=${sinkRun.ok}, waylandHevc=${waylandRun.ok}, swiftHevc5120=${isMacOs ? swiftRun.ok : "skipped(non-macOS)"}`,
    ]);
  }

  // ---------------------------------------------------------------------------
  // Goal 4: English before/after 5120x1440 doc, AGENTS.md, README, Gate & hygiene
  // ---------------------------------------------------------------------------
  {
    const docPath = join(cwd, "docs/large-screen-5120x1440-optimization.md");
    const readmePath = join(cwd, "README.md");
    const agentsPath = join(cwd, "AGENTS.md");
    const configPath = join(cwd, "proofly.config.json");

    const docText = readTextIfExists(docPath);
    const readmeText = readTextIfExists(readmePath);
    const agentsText = readTextIfExists(agentsPath);

    const docValid =
      existsSync(docPath) &&
      docText.includes("5120") &&
      docText.includes("1440") &&
      docText.includes("33.835 FPS") &&
      docText.includes("58.770 ms") &&
      docText.includes("307.20 ms") &&
      docText.includes("UNVERIFIED") &&
      findSensitiveData(docText).length === 0;

    const readmeLines = readmeText === "" ? 0 : readmeText.split(/\r?\n/).length;
    const readmeValid =
      readmeLines > 20 &&
      readmeLines <= 120 &&
      readmeText.includes("docs/large-screen-5120x1440-optimization.md") &&
      findSensitiveData(readmeText).length === 0;

    const agentsValid = agentsText.includes("large-screen-verify");

    let gateConfigured = false;
    try {
      const cfg = JSON.parse(readFileSync(configPath, "utf8"));
      gateConfigured = cfg?.gates?.local?.checks?.["large-screen-verify"]?.mode === "blocking";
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
        criterionId: "goal-9",
        step: "[#goal-9] Verify English before/after 5120x1440 benchmark documentation, concise README (<= 120 lines), and AGENTS.md",
        target: "largeScreenDocs.completeAndSanitized",
        matcher: "toEqual",
        expected: "true",
        passed: docValid && readmeValid && agentsValid,
        file: "docs/large-screen-5120x1440-optimization.md",
        line: 1,
      }),
      makeAssertion({
        criterionId: "goal-9",
        step: "[#goal-9] Verify large-screen-verify is registered as blocking in proofly.config.json with zero hygiene violations",
        target: "prooflyGate.largeScreenBlockingAndClean",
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
        rule: "large-screen/goal-9-docs-and-gate",
        message: `Large-screen docs/Gate verification failed (docValid=${docValid}, readmeLines=${readmeLines}, readmeValid=${readmeValid}, agentsValid=${agentsValid}, gateConfigured=${gateConfigured}, violations=${violationCount}).`,
        location: { file: "docs/large-screen-5120x1440-optimization.md", line: 1 },
      });
    }
    scenarios.push({
      scenario: "large-screen-goal-9-docs-and-proofly-gate",
      title: "[#goal-9] Before/after 5120x1440 English docs, AGENTS.md, concise README, and blocking Proofly Gate check",
      file: "scripts/proofly/large-screen-verify.mjs",
      line: 455,
      status: passed ? "PASS" : "FAIL",
      attempts: [passed ? "PASS" : "FAIL"],
      executedAssertions: assertions,
    });
    criteriaRows.push([
      "goal-9",
      passed ? "PASS" : "FAIL",
      `docValid=${docValid}, readmeLines=${readmeLines}, agentsValid=${agentsValid}, gateBlocking=${gateConfigured}, violations=${violationCount}`,
    ]);
  }

  const evidence = [];
  if (typeof context.evidenceDir === "string" && context.evidenceDir !== "") {
    if (benchmarkRows.length > 0) {
      writeFileSync(
        join(context.evidenceDir, "large-screen-5120x1440-benchmark.json"),
        `${JSON.stringify({ columns: ["Metric", "Observed Value"], rows: benchmarkRows }, null, 2)}\n`,
      );
      evidence.push({
        id: "large-screen-benchmark-table",
        kind: "table",
        path: "large-screen-5120x1440-benchmark.json",
        title: "5120x1440 Before vs. After Benchmark Telemetry",
      });
    }

    writeFileSync(
      join(context.evidenceDir, "large-screen-criteria.json"),
      `${JSON.stringify({ columns: ["Criterion", "Status", "Observed Details"], rows: criteriaRows }, null, 2)}\n`,
    );
    evidence.push({
      id: "large-screen-criteria-table",
      kind: "table",
      path: "large-screen-criteria.json",
      title: "Large-Screen 5120x1440 Verification Criteria",
    });

    const logBody = [
      "Quickmote Large-Screen (5120x1440) Runtime Verification",
      ...criteriaRows.map(([id, status, details]) => `  ${status.padEnd(4)} ${id}: ${details}`),
    ].join("\n");
    writeFileSync(join(context.evidenceDir, "large-screen-verify.log"), `${logBody}\n`);
    evidence.push({
      id: "large-screen-verify-log",
      kind: "log",
      path: "large-screen-verify.log",
      title: "Large-Screen 5120x1440 Verification Log",
    });
  }

  const passedCount = scenarios.filter((s) => s.status === "PASS").length;
  const unverifiedCount = scenarios.filter((s) => s.status === "UNVERIFIED").length;
  if (findings.length === 0 && unverifiedCount === 0) {
    emit({
      status: "PASS",
      summary: `Verified ${passedCount}/${scenarios.length} large-screen 5120x1440 streaming criteria.`,
      findings: [],
      evidence,
      scenarios,
    });
    return;
  }

  if (findings.length === 0 && unverifiedCount > 0) {
    emit({
      status: "UNVERIFIED",
      reason: `${unverifiedCount} large-screen criterion requires macOS Apple VideoToolbox (${passedCount}/${scenarios.length} passed on ${process.platform}).`,
      summary: `Verified ${passedCount}/${scenarios.length} large-screen criteria (${unverifiedCount} UNVERIFIED on ${process.platform}).`,
      findings: [],
      evidence,
      scenarios,
    });
    return;
  }

  emit({
    status: "FAIL",
    summary: `${findings.length} large-screen 5120x1440 verification ${findings.length === 1 ? "criterion" : "criteria"} failed (${passedCount}/${scenarios.length} passed).`,
    findings,
    evidence,
    scenarios,
  });
}

function emit(output) {
  process.stdout.write(`${JSON.stringify(output)}\n`);
}

await main();

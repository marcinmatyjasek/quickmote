#!/usr/bin/env node
/**
 * Proofly Command Check (JSON protocol): runtime verification for Quickmote Milestone M6
 * ("Complete MVP").
 *
 * Executes live runtime assertions against the 5 M6 Change Goal criteria:
 * - goal-1: Persistent/portable device identity, single-use 5-minute pairing codes, trust store
 *           with revocation, per-device permissions enforced over QUIC (`trust_pairing_tests`,
 *           `tls_tests`, and live `verify-mvp --json` `trust_and_pairing.all_passed`).
 * - goal-2: Client auto-reconnection (2-min window, instant Cancel) and host pre-session display
 *           layout & lock state restoration (`reconnect_tests`, `host_state_tests`, and live
 *           `verify-mvp --json` `reconnect_and_restore.all_passed`).
 * - goal-3: Bidirectional UTF-8 text clipboard sync over reliable QUIC stream (priority 10, loop
 *           prevention, permission-gated) and Tailscale peer discovery catalog (`clipboard_tests`,
 *           `clipboard_quic_tests`, `discovery_tests`, and live `verify-mvp --json` `clipboard_sync`).
 * - goal-4: Full MVP CLI (`m6_mvp_tests`, `resources_tests`) and live sanitized `verify-mvp --json`
 *           measuring time-to-usable (< 1000 ms), binary size (< 50 MB), click latency, and honest
 *           `UNVERIFIED` reporting for unmeasured cross-host/GUI targets.
 * - goal-5: English M6 verification report (`docs/m6-mvp-verification.md`), concise `README.md`
 *           (<= 120 lines), `AGENTS.md` mentioning `m6-verify`, blocking `m6-verify` in
 *           `proofly.config.json`, and zero hygiene/private-data violations.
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

  const findings = [];
  const scenarios = [];
  const criteriaRows = [];
  const benchRows = [];

  // Run live verify-mvp once and inspect across goal-1..goal-4
  const verifyRun = runCommand(
    "cargo",
    [
      "run",
      "-p",
      "quickmote-m2",
      "--",
      "verify-mvp",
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
  let verifyReport = null;
  if (verifyRun.ok) {
    try {
      verifyReport = JSON.parse(verifyRun.stdout);
    } catch {
      verifyReport = null;
    }
  }
  const verifyClean = verifyRun.ok && findSensitiveData(verifyRun.stdout).length === 0;

  // -------------------------------------------------------------------------
  // Goal 1: Identity, single-use pairing, trust store, permissions & portable non-persistence
  // -------------------------------------------------------------------------
  {
    const trustList = runCommand(
      "cargo",
      ["test", "-p", "quickmote-mvp", "--test", "trust_pairing_tests", "--", "--list"],
      cwd,
    );
    const tlsList = runCommand(
      "cargo",
      ["test", "-p", "quickmote-transport", "--test", "tls_tests", "--", "--list"],
      cwd,
    );
    const trustTests = trustList.ok ? countListedTests(trustList.stdout) : 0;
    const tlsTests = tlsList.ok ? countListedTests(tlsList.stdout) : 0;

    const trustRun = runCommand(
      "cargo",
      ["test", "-p", "quickmote-mvp", "--test", "trust_pairing_tests"],
      cwd,
    );
    const tlsRun = runCommand(
      "cargo",
      ["test", "-p", "quickmote-transport", "--test", "tls_tests"],
      cwd,
    );

    const liveTrustOk =
      verifyReport !== null &&
      verifyReport?.trust_and_pairing?.all_passed === true &&
      verifyReport?.trust_and_pairing?.portable_writes_zero_files === true &&
      verifyReport?.trust_and_pairing?.view_only_strips_input_and_clipboard === true &&
      verifyReport?.trust_and_pairing?.revoked_client_rejected_access_denied === true &&
      verifyReport?.trust_and_pairing?.unpaired_client_rejected_access_denied === true;

    const assertions = [
      makeAssertion({
        criterionId: "goal-1",
        step: "[#goal-1] Run quickmote-mvp trust_pairing_tests and quickmote-transport tls_tests TDD suites",
        target: "m6Trust.unitAndTransportTlsSuitesPassed",
        matcher: "toEqual",
        expected: "true",
        passed: trustTests >= 6 && tlsTests >= 4 && trustRun.ok && tlsRun.ok,
        file: "crates/quickmote-mvp/src/trust.rs",
        line: 1,
      }),
      makeAssertion({
        criterionId: "goal-1",
        step: "[#goal-1] Verify live verify-mvp trust_and_pairing mutual-TLS permissions, revocation, and portable non-persistence",
        target: "verifyMvp.trustAndPairingAllPassed",
        matcher: "toEqual",
        expected: "true",
        passed: liveTrustOk,
        file: "crates/quickmote-m2/src/m6_mvp.rs",
        line: 1,
      }),
    ];

    const passed = assertions.every((a) => a.passed);
    if (!passed) {
      findings.push({
        severity: "error",
        rule: "m6/goal-1-trust-pairing",
        message: `M6 trust/pairing verification failed (trustTests=${trustTests}, tlsTests=${tlsTests}, trustRun=${trustRun.ok}, tlsRun=${tlsRun.ok}, liveTrustOk=${liveTrustOk}).`,
        location: { file: "crates/quickmote-mvp/src/trust.rs", line: 1 },
      });
    }
    scenarios.push({
      scenario: "m6-goal-1-identity-pairing-trust-permissions-portable",
      title: "[#goal-1] Persistent/portable identity, single-use pairing, trust revocation, and QUIC permission enforcement",
      file: "scripts/proofly/m6-verify.mjs",
      line: 185,
      status: passed ? "PASS" : "FAIL",
      attempts: [passed ? "PASS" : "FAIL"],
      executedAssertions: assertions,
    });
    criteriaRows.push([
      "goal-1",
      passed ? "PASS" : "FAIL",
      `trustTests=${trustTests}, tlsTests=${tlsTests}, liveTrust=${liveTrustOk}`,
    ]);
  }

  // -------------------------------------------------------------------------
  // Goal 2: Auto-reconnection (2-min, instant Cancel) & host pre-session state restoration
  // -------------------------------------------------------------------------
  {
    const reconnectList = runCommand(
      "cargo",
      ["test", "-p", "quickmote-mvp", "--test", "reconnect_tests", "--", "--list"],
      cwd,
    );
    const hostStateList = runCommand(
      "cargo",
      ["test", "-p", "quickmote-mvp", "--test", "host_state_tests", "--", "--list"],
      cwd,
    );
    const reconnectTests = reconnectList.ok ? countListedTests(reconnectList.stdout) : 0;
    const hostStateTests = hostStateList.ok ? countListedTests(hostStateList.stdout) : 0;

    const suitesRun = runCommand(
      "cargo",
      ["test", "-p", "quickmote-mvp", "--test", "reconnect_tests", "--test", "host_state_tests"],
      cwd,
    );

    const liveReconnectOk =
      verifyReport !== null &&
      verifyReport?.reconnect_and_restore?.all_passed === true &&
      verifyReport?.reconnect_and_restore?.reconnect_within_grace_preserves_state === true &&
      verifyReport?.reconnect_and_restore?.session_cancel_restores_layout_and_relocks === true &&
      verifyReport?.reconnect_and_restore?.preserved_apps_and_kept_signed_in === true &&
      verifyReport?.reconnect_and_restore?.disconnect_timeout_restores_without_cancel === true;

    const assertions = [
      makeAssertion({
        criterionId: "goal-2",
        step: "[#goal-2] Run quickmote-mvp reconnect_tests and host_state_tests TDD suites",
        target: "m6Lifecycle.reconnectAndHostStateSuitesPassed",
        matcher: "toEqual",
        expected: "true",
        passed: reconnectTests >= 5 && hostStateTests >= 5 && suitesRun.ok,
        file: "crates/quickmote-mvp/src/host_state.rs",
        line: 1,
      }),
      makeAssertion({
        criterionId: "goal-2",
        step: "[#goal-2] Verify live verify-mvp reconnect_and_restore grace window, SessionCancel, and 120s timeout",
        target: "verifyMvp.reconnectAndRestoreAllPassed",
        matcher: "toEqual",
        expected: "true",
        passed: liveReconnectOk,
        file: "crates/quickmote-m2/src/m6_mvp.rs",
        line: 1,
      }),
    ];

    const passed = assertions.every((a) => a.passed);
    if (!passed) {
      findings.push({
        severity: "error",
        rule: "m6/goal-2-reconnect-restore",
        message: `M6 reconnect/restore verification failed (reconnectTests=${reconnectTests}, hostStateTests=${hostStateTests}, suitesRun=${suitesRun.ok}, liveReconnectOk=${liveReconnectOk}).`,
        location: { file: "crates/quickmote-mvp/src/host_state.rs", line: 1 },
      });
    }
    scenarios.push({
      scenario: "m6-goal-2-reconnect-and-host-state-restoration",
      title: "[#goal-2] Client 2-min auto-reconnection (instant Cancel) and host display/lock state restoration",
      file: "scripts/proofly/m6-verify.mjs",
      line: 263,
      status: passed ? "PASS" : "FAIL",
      attempts: [passed ? "PASS" : "FAIL"],
      executedAssertions: assertions,
    });
    criteriaRows.push([
      "goal-2",
      passed ? "PASS" : "FAIL",
      `reconnectTests=${reconnectTests}, hostStateTests=${hostStateTests}, liveRestore=${liveReconnectOk}`,
    ]);
  }

  // -------------------------------------------------------------------------
  // Goal 3: Bidirectional QUIC clipboard sync (priority 10, loop-free) & Tailscale discovery
  // -------------------------------------------------------------------------
  {
    const protoClipRun = runCommand(
      "cargo",
      ["test", "-p", "quickmote-protocol", "--test", "clipboard_tests"],
      cwd,
    );
    const transClipRun = runCommand(
      "cargo",
      ["test", "-p", "quickmote-transport", "--test", "clipboard_quic_tests"],
      cwd,
    );
    const mvpClipDiscRun = runCommand(
      "cargo",
      ["test", "-p", "quickmote-mvp", "--test", "clipboard_tests", "--test", "discovery_tests"],
      cwd,
    );

    const liveClipboardOk =
      verifyReport !== null &&
      verifyReport?.clipboard_sync?.all_passed === true &&
      verifyReport?.clipboard_sync?.client_to_host_polish_utf8_verified === true &&
      verifyReport?.clipboard_sync?.host_to_client_polish_utf8_verified === true &&
      verifyReport?.clipboard_sync?.zero_echo_loop_verified === true;

    const assertions = [
      makeAssertion({
        criterionId: "goal-3",
        step: "[#goal-3] Run protocol/transport/mvp clipboard_tests, clipboard_quic_tests, and discovery_tests TDD suites",
        target: "m6ClipboardAndDiscovery.suitesPassed",
        matcher: "toEqual",
        expected: "true",
        passed: protoClipRun.ok && transClipRun.ok && mvpClipDiscRun.ok,
        file: "crates/quickmote-transport/src/clipboard.rs",
        line: 1,
      }),
      makeAssertion({
        criterionId: "goal-3",
        step: "[#goal-3] Verify live verify-mvp bidirectional Polish UTF-8 QUIC clipboard sync and zero echo loop",
        target: "verifyMvp.clipboardSyncAllPassed",
        matcher: "toEqual",
        expected: "true",
        passed: liveClipboardOk,
        file: "crates/quickmote-m2/src/m6_mvp.rs",
        line: 1,
      }),
    ];

    const passed = assertions.every((a) => a.passed);
    if (!passed) {
      findings.push({
        severity: "error",
        rule: "m6/goal-3-clipboard-discovery",
        message: `M6 clipboard/discovery verification failed (proto=${protoClipRun.ok}, transport=${transClipRun.ok}, mvp=${mvpClipDiscRun.ok}, liveClipboard=${liveClipboardOk}).`,
        location: { file: "crates/quickmote-transport/src/clipboard.rs", line: 1 },
      });
    }
    scenarios.push({
      scenario: "m6-goal-3-clipboard-quic-and-tailscale-discovery",
      title: "[#goal-3] Bidirectional QUIC clipboard sync (priority 10, loop-free) and Tailscale peer catalog",
      file: "scripts/proofly/m6-verify.mjs",
      line: 336,
      status: passed ? "PASS" : "FAIL",
      attempts: [passed ? "PASS" : "FAIL"],
      executedAssertions: assertions,
    });
    criteriaRows.push([
      "goal-3",
      passed ? "PASS" : "FAIL",
      `protoClip=${protoClipRun.ok}, quicClip=${transClipRun.ok}, mvpClipDisc=${mvpClipDiscRun.ok}, liveClip=${liveClipboardOk}`,
    ]);
  }

  // -------------------------------------------------------------------------
  // Goal 4: Full MVP CLI, resources evaluator, and live verify-mvp performance/resource report
  // -------------------------------------------------------------------------
  {
    const m6CliRun = runCommand(
      "cargo",
      ["test", "-p", "quickmote-m2", "--test", "m6_mvp_tests"],
      cwd,
    );
    const resRun = runCommand(
      "cargo",
      ["test", "-p", "quickmote-mvp", "--test", "resources_tests"],
      cwd,
    );

    const pr = verifyReport?.performance_and_resources;
    const resEvals = Array.isArray(pr?.resource_evaluations) ? pr.resource_evaluations : [];
    const hasHonestUnverified =
      resEvals.some((ev) => ev?.status === "UNVERIFIED") &&
      Array.isArray(verifyReport?.unverified_items) &&
      verifyReport.unverified_items.length > 0;
    const usableFrameOk =
      typeof pr?.time_to_usable_ms === "number" &&
      pr.time_to_usable_ms > 0 &&
      pr.time_to_usable_ms < 1000.0 &&
      typeof pr.achieved_fps === "number" &&
      pr.achieved_fps > 0;
    const livePerfOk =
      verifyReport !== null &&
      verifyClean &&
      verifyReport.mode === "verify-mvp" &&
      verifyReport?.bidirectional_readiness?.all_passed === true &&
      usableFrameOk &&
      typeof pr?.dropped_frame_pct === "number" &&
      pr.dropped_frame_pct < 1.0 &&
      typeof pr?.click_p50_ms === "number" &&
      pr.click_p50_ms < 30.0 &&
      typeof pr?.click_p95_ms === "number" &&
      pr.click_p95_ms < 50.0 &&
      typeof pr?.click_p99_ms === "number" &&
      pr.click_p99_ms < 80.0 &&
      typeof pr?.binary_size_mb === "number" &&
      pr.binary_size_mb < 50.0 &&
      (pr.process_rss_mb === null ||
        (typeof pr.process_rss_mb === "number" && pr.process_rss_mb < 250.0)) &&
      pr.click_timeouts === 0 &&
      hasHonestUnverified;

    if (pr) {
      benchRows.push(["Pipeline", `${pr.width}x${pr.height}@${pr.target_fps} (${pr.codec} / ${pr.encoder_backend} -> ${pr.decoder_backend})`]);
      benchRows.push(["Time to Usable Desktop", `${pr.time_to_usable_ms} ms (< 1000 ms)`]);
      benchRows.push(["Click Latency P50 / P95 / P99", `${pr.click_p50_ms} / ${pr.click_p95_ms} / ${pr.click_p99_ms} ms`]);
      benchRows.push(["Binary Size (quickmote-m2)", `${pr.binary_size_mb} MB (< 50 MB)`]);
      if (typeof pr.process_rss_mb === "number") {
        benchRows.push(["Process RSS", `${pr.process_rss_mb} MB`]);
      }
    }

    const assertions = [
      makeAssertion({
        criterionId: "goal-4",
        step: "[#goal-4] Run quickmote-m2 m6_mvp_tests and quickmote-mvp resources_tests TDD suites",
        target: "m6CliAndResources.suitesPassed",
        matcher: "toEqual",
        expected: "true",
        passed: m6CliRun.ok && resRun.ok,
        file: "crates/quickmote-m2/tests/m6_mvp_tests.rs",
        line: 1,
      }),
      makeAssertion({
        criterionId: "goal-12",
        step: "[#goal-12] Confirm the MVP integration suite passes and verify-mvp decodes a usable frame within 1000 ms",
        target: "verifyMvp.decodedWithinOneSecond",
        matcher: "toEqual",
        expected: "true",
        passed: m6CliRun.ok && verifyRun.ok && usableFrameOk,
        file: "crates/quickmote-m2/tests/m6_mvp_tests.rs",
        line: 1048,
      }),
      makeAssertion({
        criterionId: "goal-4",
        step: "[#goal-4] Verify live sanitized verify-mvp --json reports time_to_usable < 1000 ms, binary < 50 MB, bidirectional readiness, and honest UNVERIFIED items",
        target: "verifyMvp.liveTelemetryAndHonestUnverifiedPassed",
        matcher: "toEqual",
        expected: "true",
        passed: livePerfOk,
        file: "crates/quickmote-m2/src/m6_mvp.rs",
        line: 1,
      }),
    ];

    const passed = assertions.every((a) => a.passed);
    if (!passed) {
      findings.push({
        severity: "error",
        rule: "m6/goal-4-cli-and-verify-mvp",
        message: `M6 CLI/verify-mvp failed (m6Cli=${m6CliRun.ok}, res=${resRun.ok}, verifyOk=${verifyRun.ok}, clean=${verifyClean}, livePerf=${livePerfOk}).`,
        location: { file: "crates/quickmote-m2/src/m6_mvp.rs", line: 1 },
      });
    }
    scenarios.push({
      scenario: "m6-goal-4-mvp-cli-and-live-verify-mvp",
      title: "[#goal-4] Full MVP CLI and live verify-mvp performance/resource audit with honest UNVERIFIED items",
      file: "scripts/proofly/m6-verify.mjs",
      line: 400,
      status: passed ? "PASS" : "FAIL",
      attempts: [passed ? "PASS" : "FAIL"],
      executedAssertions: assertions,
    });
    criteriaRows.push([
      "goal-4",
      passed ? "PASS" : "FAIL",
      `m6Cli=${m6CliRun.ok}, resTests=${resRun.ok}, ttuMs=${pr?.time_to_usable_ms}, binMB=${pr?.binary_size_mb}, unverifiedHonest=${hasHonestUnverified}`,
    ]);
  }

  // -------------------------------------------------------------------------
  // Goal 5: English M6 docs, concise README (<= 120 lines), AGENTS.md, blocking Gate & hygiene
  // -------------------------------------------------------------------------
  {
    const docText = readTextIfExists(join(cwd, "docs/m6-mvp-verification.md"));
    const readmeText = readTextIfExists(join(cwd, "README.md"));
    const agentsText = readTextIfExists(join(cwd, "AGENTS.md"));
    const configText = readTextIfExists(join(cwd, "proofly.config.json"));

    const readmeLines = readmeText ? readmeText.trimEnd().split(/\r?\n/).length : 0;
    const docValid =
      docText.length > 500 &&
      docText.includes("verify-mvp") &&
      docText.includes("AccessDenied") &&
      docText.includes("UNVERIFIED") &&
      docText.includes("1440") &&
      findSensitiveData(docText).length === 0;
    const readmeValid =
      readmeLines > 20 &&
      readmeLines <= 120 &&
      readmeText.includes("Milestone M6") &&
      readmeText.includes("verify-mvp") &&
      readmeText.includes("docs/m6-mvp-verification.md") &&
      findSensitiveData(readmeText).length === 0;
    const agentsValid = agentsText.includes("m6-verify");

    let gateConfigured = false;
    try {
      const cfg = JSON.parse(configText);
      gateConfigured =
        Boolean(cfg?.checks?.["m6-verify"]) &&
        cfg?.gates?.local?.checks?.["m6-verify"]?.mode === "blocking";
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
        step: "[#goal-5] Verify English docs/m6-mvp-verification.md, concise README.md (<= 120 lines), and AGENTS.md",
        target: "m6Docs.completeAndSanitized",
        matcher: "toEqual",
        expected: "true",
        passed: docValid && readmeValid && agentsValid,
        file: "docs/m6-mvp-verification.md",
        line: 1,
      }),
      makeAssertion({
        criterionId: "goal-5",
        step: "[#goal-5] Verify m6-verify is registered as blocking in proofly.config.json with zero hygiene violations",
        target: "m6Gate.blockingAndClean",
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
        rule: "m6/goal-5-docs-and-gate",
        message: `M6 docs/Gate check failed (docValid=${docValid}, readmeLines=${readmeLines}, readmeValid=${readmeValid}, agentsValid=${agentsValid}, gateConfigured=${gateConfigured}, violations=${violationCount}).`,
        location: { file: "docs/m6-mvp-verification.md", line: 1 },
      });
    }
    scenarios.push({
      scenario: "m6-goal-5-docs-and-proofly-gate",
      title: "[#goal-5] English M6 docs, concise README, AGENTS.md, and blocking Proofly Gate check",
      file: "scripts/proofly/m6-verify.mjs",
      line: 486,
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
        join(context.evidenceDir, "m6-mvp-benchmark.json"),
        `${JSON.stringify({ columns: ["Metric", "Observed Value"], rows: benchRows }, null, 2)}\n`,
      );
      evidence.push({
        id: "m6-mvp-benchmark-table",
        kind: "table",
        path: "m6-mvp-benchmark.json",
        title: "M6 Complete MVP Live Loopback Telemetry",
      });
    }

    writeFileSync(
      join(context.evidenceDir, "m6-criteria.json"),
      `${JSON.stringify({ columns: ["Criterion", "Status", "Observed Details"], rows: criteriaRows }, null, 2)}\n`,
    );
    evidence.push({
      id: "m6-criteria-table",
      kind: "table",
      path: "m6-criteria.json",
      title: "Milestone M6 Verification Criteria",
    });

    const logBody = [
      "Quickmote Milestone M6 Complete MVP Runtime Verification",
      ...criteriaRows.map(([id, status, details]) => `  ${status.padEnd(4)} ${id}: ${details}`),
    ].join("\n");
    writeFileSync(join(context.evidenceDir, "m6-verify.log"), `${logBody}\n`);
    evidence.push({
      id: "m6-verify-log",
      kind: "log",
      path: "m6-verify.log",
      title: "Milestone M6 Verification Log",
    });
  }

  const passedCount = scenarios.filter((s) => s.status === "PASS").length;
  if (findings.length === 0) {
    emit({
      status: "PASS",
      summary: `Verified ${passedCount}/${scenarios.length} Milestone M6 Complete MVP criteria.`,
      findings: [],
      evidence,
      scenarios,
    });
    return;
  }

  emit({
    status: "FAIL",
    summary: `Milestone M6 verification failed (${passedCount}/${scenarios.length} scenarios passed).`,
    findings,
    evidence,
    scenarios,
  });
}

main().catch((error) => {
  emit({
    status: "FAIL",
    summary: "Milestone M6 verification script crashed.",
    findings: [
      {
        severity: "error",
        rule: "m6/script-error",
        message: String(error?.stack || error),
        location: { file: "scripts/proofly/m6-verify.mjs", line: 1 },
      },
    ],
    evidence: [],
    scenarios: [],
  });
});

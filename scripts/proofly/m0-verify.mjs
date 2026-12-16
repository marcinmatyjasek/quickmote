#!/usr/bin/env node
/**
 * Proofly Command Check (JSON protocol): runtime verification for Quickmote Milestone M0.
 *
 * Executes live runtime assertions against the M0 deliverables (baseline report,
 * `quickmote-probe` CLI output and tests, 5-state feasibility matrix, English README,
 * and repository/Gate hygiene) and emits Proofly Scenarios with `executedAssertions`
 * linked to Change Goal criteria (`goal-1` through `goal-5`).
 */

import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const REQUIRED_SESSION_STATES = [
  "active_desktop",
  "locked_screen",
  "no_signed_in_user",
  "post_reboot_pre_login",
  "headless_no_monitor",
];

const VALID_SUPPORT_STATUSES = new Set([
  "confirmed",
  "unavailable",
  "missing_permission",
  "unknown",
]);

const VALID_BASIS_VALUES = new Set(["observed", "hypothesis"]);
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
  const tableRows = [];

  const feasibilityPath = join(cwd, "docs/m0-feasibility.md");
  const readmePath = join(cwd, "README.md");
  const configPath = join(cwd, "proofly.config.json");
  const probeTestsPath = join(cwd, "crates/quickmote-probe/tests/probe_tests.rs");

  const feasibilityText = existsSync(feasibilityPath) ? readFileSync(feasibilityPath, "utf8") : "";
  const readmeText = existsSync(readmePath) ? readFileSync(readmePath, "utf8") : "";
  const probeTestsText = existsSync(probeTestsPath) ? readFileSync(probeTestsPath, "utf8") : "";

  // ---------------------------------------------------------------------------
  // Goal 1: Baseline Mac and Ubuntu (if reachable) configurations and Tailscale
  // path are recorded without private data
  // ---------------------------------------------------------------------------
  {
    const hasMacBaseline =
      feasibilityText.includes("<mac-host>") &&
      feasibilityText.includes("macOS") &&
      feasibilityText.includes("FileVault");
    const hasUbuntuStatus =
      feasibilityText.includes("<ubuntu-host>") &&
      feasibilityText.includes("UNVERIFIED") &&
      feasibilityText.includes("cargo run -p quickmote-probe");
    const hasTailscalePath =
      feasibilityText.includes("Tailscale") &&
      /\bdirect\b/i.test(feasibilityText) &&
      feasibilityText.includes("RTT");
    const leakCount = findSensitiveData(feasibilityText).length;

    const assertions = [
      makeAssertion({
        criterionId: "goal-1",
        step: "[#goal-1] Baseline Mac and Ubuntu configurations and Tailscale path recorded without private data",
        target: "feasibilityReport.hasMacBaselineAndUbuntuStatusAndTailscalePath",
        matcher: "toEqual",
        expected: "true",
        passed: hasMacBaseline && hasUbuntuStatus && hasTailscalePath,
        file: "docs/m0-feasibility.md",
        line: 1,
      }),
      makeAssertion({
        criterionId: "goal-1",
        step: "[#goal-1] Baseline report contains no private data",
        target: "feasibilityReport.privateDataLeaks",
        matcher: "toEqual",
        expected: "0",
        passed: leakCount === 0,
        file: "docs/m0-feasibility.md",
        line: 1,
      }),
    ];

    const passed = assertions.every((a) => a.passed);
    if (!passed) {
      findings.push({
        severity: "error",
        rule: "m0/goal-1-baseline",
        message: `M0 baseline report verification failed (mac=${hasMacBaseline}, ubuntu=${hasUbuntuStatus}, tailscale=${hasTailscalePath}, leaks=${leakCount}).`,
        location: { file: "docs/m0-feasibility.md", line: 1 },
      });
    }
    scenarios.push({
      scenario: "m0-goal-1-baseline-report",
      title: "[#goal-1] Baseline Mac and Ubuntu configurations and Tailscale path without private data",
      file: "scripts/proofly/m0-verify.mjs",
      line: 147,
      status: passed ? "PASS" : "FAIL",
      attempts: [passed ? "PASS" : "FAIL"],
      executedAssertions: assertions,
    });
    tableRows.push([
      "goal-1",
      passed ? "PASS" : "FAIL",
      `mac=${hasMacBaseline}, ubuntu=${hasUbuntuStatus}, tailscale=${hasTailscalePath}, leaks=${leakCount}`,
    ]);
  }

  // ---------------------------------------------------------------------------
  // Goal 2: Runnable read-only Rust capability probe distinguishes confirmed,
  // unavailable, missing-permission, and unknown states with unit tests
  // ---------------------------------------------------------------------------
  let liveReport = null;
  {
    const probeRun = runCommand("cargo", ["run", "-q", "-p", "quickmote-probe", "--", "--json"], cwd);
    let jsonValid = false;
    let validSchema = false;
    let validStatuses = false;
    let outputClean = false;

    if (probeRun.ok) {
      try {
        liveReport = JSON.parse(probeRun.stdout);
        jsonValid = liveReport !== null && typeof liveReport === "object";
        validSchema =
          liveReport.schema_version === 1 &&
          Array.isArray(liveReport.capabilities) &&
          liveReport.capabilities.length > 0 &&
          Array.isArray(liveReport.session_matrix);
        validStatuses =
          Array.isArray(liveReport.capabilities) &&
          liveReport.capabilities.every((cap) => VALID_SUPPORT_STATUSES.has(cap.status));
        outputClean = findSensitiveData(probeRun.stdout).length === 0;
      } catch {
        jsonValid = false;
      }
    }

    const probeTestRun = runCommand("cargo", ["test", "-p", "quickmote-probe", "--", "--list"], cwd);
    const listedTests = probeTestRun.ok
      ? probeTestRun.stdout
          .split(/\r?\n/)
          .filter((line) => line.endsWith(": test")).length
      : 0;
    const testsCoverTaxonomy =
      probeTestsText.includes("SupportStatus::Confirmed") &&
      probeTestsText.includes("SupportStatus::Unavailable") &&
      probeTestsText.includes("SupportStatus::MissingPermission") &&
      probeTestsText.includes("SupportStatus::Unknown") &&
      listedTests >= 10;

    const assertions = [
      makeAssertion({
        criterionId: "goal-2",
        step: "[#goal-2] Run quickmote-probe --json and verify valid sanitized schema and status taxonomy",
        target: "quickmoteProbe.liveJsonValidAndSanitized",
        matcher: "toEqual",
        expected: "true",
        passed: probeRun.ok && jsonValid && validSchema && validStatuses && outputClean,
        file: "crates/quickmote-probe/src/main.rs",
        line: 1,
      }),
      makeAssertion({
        criterionId: "goal-2",
        step: "[#goal-2] Verify probe unit and integration tests distinguish all four support statuses",
        target: "quickmoteProbe.testsCoverAllFourStatuses",
        matcher: "toEqual",
        expected: "true",
        passed: testsCoverTaxonomy,
        file: "crates/quickmote-probe/tests/probe_tests.rs",
        line: 1,
      }),
    ];

    const passed = assertions.every((a) => a.passed);
    if (!passed) {
      findings.push({
        severity: "error",
        rule: "m0/goal-2-probe",
        message: `quickmote-probe verification failed (probeOk=${probeRun.ok}, schema=${validSchema}, statuses=${validStatuses}, clean=${outputClean}, tests=${listedTests}, taxonomy=${testsCoverTaxonomy}).`,
        location: { file: "crates/quickmote-probe/src/lib.rs", line: 1 },
      });
    }
    scenarios.push({
      scenario: "m0-goal-2-rust-capability-probe",
      title: "[#goal-2] Runnable read-only Rust capability probe and unit tests",
      file: "scripts/proofly/m0-verify.mjs",
      line: 205,
      status: passed ? "PASS" : "FAIL",
      attempts: [passed ? "PASS" : "FAIL"],
      executedAssertions: assertions,
    });
    tableRows.push([
      "goal-2",
      passed ? "PASS" : "FAIL",
      `schema=${validSchema}, statuses=${validStatuses}, clean=${outputClean}, tests=${listedTests}`,
    ]);
  }

  // ---------------------------------------------------------------------------
  // Goal 3: Feasibility assessment separates observations, hypotheses, and
  // pending M1/M5 tests across session states
  // ---------------------------------------------------------------------------
  {
    const liveStates = Array.isArray(liveReport?.session_matrix)
      ? liveReport.session_matrix.map((row) => row.state)
      : [];
    const liveHasAllFiveStates = REQUIRED_SESSION_STATES.every((state) => liveStates.includes(state));
    const liveHasBasisAndMilestone =
      Array.isArray(liveReport?.session_matrix) &&
      liveReport.session_matrix.length === REQUIRED_SESSION_STATES.length &&
      liveReport.session_matrix.every(
        (row) =>
          VALID_BASIS_VALUES.has(row.basis) &&
          typeof row.pending_milestone === "string" &&
          row.pending_milestone.length > 0,
      );

    const docSeparatesSections =
      feasibilityText.includes("## Confirmed Observations") &&
      feasibilityText.includes("## Hypotheses") &&
      feasibilityText.includes("## Blockers & Missing Prerequisites") &&
      feasibilityText.includes("## Pending M1 & M5 Experiments") &&
      REQUIRED_SESSION_STATES.every((state) => feasibilityText.includes(state));

    const assertions = [
      makeAssertion({
        criterionId: "goal-3",
        step: "[#goal-3] Verify live probe session matrix covers all five host session states with basis and milestone",
        target: "feasibilityMatrix.liveStatesAndBasisComplete",
        matcher: "toEqual",
        expected: "true",
        passed: liveHasAllFiveStates && liveHasBasisAndMilestone,
        file: "crates/quickmote-probe/src/model.rs",
        line: 1,
      }),
      makeAssertion({
        criterionId: "goal-3",
        step: "[#goal-3] Verify feasibility report separates confirmed observations, hypotheses, blockers, and pending M1/M5 experiments",
        target: "feasibilityReport.sectionsSeparatedAcrossSessionStates",
        matcher: "toEqual",
        expected: "true",
        passed: docSeparatesSections,
        file: "docs/m0-feasibility.md",
        line: 1,
      }),
    ];

    const passed = assertions.every((a) => a.passed);
    if (!passed) {
      findings.push({
        severity: "error",
        rule: "m0/goal-3-feasibility",
        message: `Feasibility separation verification failed (liveStates=${liveHasAllFiveStates}, liveBasis=${liveHasBasisAndMilestone}, docSections=${docSeparatesSections}).`,
        location: { file: "docs/m0-feasibility.md", line: 86 },
      });
    }
    scenarios.push({
      scenario: "m0-goal-3-feasibility-separation",
      title: "[#goal-3] Feasibility assessment separates observations, hypotheses, and pending M1/M5 tests",
      file: "scripts/proofly/m0-verify.mjs",
      line: 277,
      status: passed ? "PASS" : "FAIL",
      attempts: [passed ? "PASS" : "FAIL"],
      executedAssertions: assertions,
    });
    tableRows.push([
      "goal-3",
      passed ? "PASS" : "FAIL",
      `liveStates=${liveStates.length}/5, basis=${liveHasBasisAndMilestone}, docSections=${docSeparatesSections}`,
    ]);
  }

  // ---------------------------------------------------------------------------
  // Goal 4: Concise English README.md documents overview, capabilities,
  // prerequisites, and tested commands
  // ---------------------------------------------------------------------------
  {
    const readmeLines = readmeText === "" ? 0 : readmeText.split(/\r?\n/).length;
    const isConcise = readmeLines > 20 && readmeLines <= 150;
    const hasRequiredSections =
      readmeText.includes("## Overview") &&
      readmeText.includes("## Current Status") &&
      readmeText.includes("## Prerequisites") &&
      readmeText.includes("## Commands") &&
      readmeText.includes("docs/m0-feasibility.md");
    const hasTestedCommands =
      readmeText.includes("cargo run -p quickmote-probe -- --text") &&
      readmeText.includes("cargo run -p quickmote-probe -- --json") &&
      readmeText.includes("proofly run") &&
      readmeText.includes("cargo fmt --all -- --check") &&
      readmeText.includes("cargo clippy --workspace --all-targets -- -D warnings") &&
      readmeText.includes("cargo test --workspace");

    const assertions = [
      makeAssertion({
        criterionId: "goal-4",
        step: "[#goal-4] Verify concise English README.md contains overview, capabilities, prerequisites, and tested commands",
        target: "readme.conciseWithOverviewCapabilitiesPrerequisitesAndCommands",
        matcher: "toEqual",
        expected: "true",
        passed: isConcise && hasRequiredSections && hasTestedCommands,
        file: "README.md",
        line: 1,
      }),
    ];

    const passed = assertions.every((a) => a.passed);
    if (!passed) {
      findings.push({
        severity: "error",
        rule: "m0/goal-4-readme",
        message: `README.md verification failed (lines=${readmeLines}, sections=${hasRequiredSections}, commands=${hasTestedCommands}).`,
        location: { file: "README.md", line: 1 },
      });
    }
    scenarios.push({
      scenario: "m0-goal-4-english-readme",
      title: "[#goal-4] Concise English README.md documents overview, capabilities, prerequisites, and tested commands",
      file: "scripts/proofly/m0-verify.mjs",
      line: 337,
      status: passed ? "PASS" : "FAIL",
      attempts: [passed ? "PASS" : "FAIL"],
      executedAssertions: assertions,
    });
    tableRows.push([
      "goal-4",
      passed ? "PASS" : "FAIL",
      `lines=${readmeLines}, sections=${hasRequiredSections}, commands=${hasTestedCommands}`,
    ]);
  }

  // ---------------------------------------------------------------------------
  // Goal 5: Full Proofly local Gate passes with no private data or unintended
  // files in the commit (runs only after dependsOn core checks pass)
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
      gateConfigured = ["repo-hygiene", "rust-bypass", "format", "clippy", "test", "rust-doc"].every(
        (id) => localChecks[id]?.mode === "blocking",
      );
    } catch {
      gateConfigured = false;
    }

    const assertions = [
      makeAssertion({
        criterionId: "goal-5",
        step: "[#goal-5] Full Proofly local Gate passes with no private data or unintended files",
        target: "repository.privateDataAndUnintendedFileViolations",
        matcher: "toEqual",
        expected: "0",
        passed: trackedRun.ok && violationCount === 0,
        file: "proofly.config.json",
        line: 1,
      }),
      makeAssertion({
        criterionId: "goal-5",
        step: "[#goal-5] All core Proofly local Gate checks are configured as blocking prerequisites",
        target: "prooflyGate.allCoreChecksBlocking",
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
        rule: "m0/goal-5-gate-hygiene",
        message: `Gate/commit hygiene verification failed (gitOk=${trackedRun.ok}, violations=${violationCount}, gateConfigured=${gateConfigured}).`,
        location: { file: "proofly.config.json", line: 1 },
      });
    }
    scenarios.push({
      scenario: "m0-goal-5-gate-and-commit-hygiene",
      title: "[#goal-5] Full Proofly local Gate passes with no private data or unintended files",
      file: "scripts/proofly/m0-verify.mjs",
      line: 389,
      status: passed ? "PASS" : "FAIL",
      attempts: [passed ? "PASS" : "FAIL"],
      executedAssertions: assertions,
    });
    tableRows.push([
      "goal-5",
      passed ? "PASS" : "FAIL",
      `files=${allFiles.length}, violations=${violationCount}, gateBlocking=${gateConfigured}`,
    ]);
  }

  const evidence = [];
  if (typeof context.evidenceDir === "string" && context.evidenceDir !== "") {
    const table = {
      columns: ["Criterion", "Status", "Observed Details"],
      rows: tableRows,
    };
    writeFileSync(join(context.evidenceDir, "m0-criteria.json"), `${JSON.stringify(table, null, 2)}\n`);
    evidence.push({
      id: "m0-criteria-table",
      kind: "table",
      path: "m0-criteria.json",
      title: "M0 Verification Criteria",
    });

    const logBody = [
      "Quickmote Milestone M0 Runtime Verification",
      ...tableRows.map(([id, status, details]) => `  ${status.padEnd(4)} ${id}: ${details}`),
    ].join("\n");
    writeFileSync(join(context.evidenceDir, "m0-verify.log"), `${logBody}\n`);
    evidence.push({
      id: "m0-verify-log",
      kind: "log",
      path: "m0-verify.log",
      title: "M0 Verification Log",
    });
  }

  const passedCount = scenarios.filter((s) => s.status === "PASS").length;
  if (findings.length === 0) {
    emit({
      status: "PASS",
      summary: `Verified ${passedCount}/${scenarios.length} M0 runtime criteria.`,
      findings: [],
      evidence,
      scenarios,
    });
    return;
  }

  emit({
    status: "FAIL",
    summary: `${findings.length} M0 runtime verification ${findings.length === 1 ? "criterion" : "criteria"} failed (${passedCount}/${scenarios.length} passed).`,
    findings,
    evidence,
    scenarios,
  });
}

function emit(output) {
  process.stdout.write(`${JSON.stringify(output)}\n`);
}

await main();

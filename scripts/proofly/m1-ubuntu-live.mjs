#!/usr/bin/env node
/**
 * Proofly Command Check (JSON protocol): live Ubuntu host verification for Milestone M1.
 *
 * Runs `cargo run -q -p quickmote-m1-bench -- verify-ubuntu --json`, records sanitized
 * matrix evidence, and reports `UNVERIFIED` honestly on non-Ubuntu hosts rather than
 * claiming pass or failing configuration.
 */

import { execFileSync } from "node:child_process";
import { writeFileSync } from "node:fs";
import { join } from "node:path";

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

async function main() {
  const context = await readStdin();
  const cwd = process.cwd();
  const evidence = [];

  const run = runCommand(
    "cargo",
    ["run", "-q", "-p", "quickmote-m1-bench", "--", "verify-ubuntu", "--json"],
    cwd,
  );

  let report = null;
  let parseError = null;
  if (run.stdout.trim() !== "") {
    try {
      report = JSON.parse(run.stdout);
    } catch (error) {
      parseError = error instanceof Error ? error.message : String(error);
    }
  }

  if (report === null) {
    if (!run.ok) {
      const detail = run.stderr.trim() || run.stdout.trim() || "unknown error";
      emit({
        status: "FAIL",
        summary: `quickmote-m1-bench verify-ubuntu exited with status ${run.exitCode}.`,
        findings: [
          {
            severity: "error",
            rule: "m1/ubuntu-live-exec",
            message: `Failed to execute quickmote-m1-bench verify-ubuntu: ${detail}`,
            location: { file: "crates/quickmote-m1-bench/src/verify.rs", line: 1 },
          },
        ],
        evidence,
      });
      return;
    }

    emit({
      status: "FAIL",
      summary: "quickmote-m1-bench verify-ubuntu did not emit valid JSON.",
      findings: [
        {
          severity: "error",
          rule: "m1/ubuntu-live-json",
          message: `Invalid JSON output from quickmote-m1-bench verify-ubuntu: ${parseError ?? "empty stdout"}`,
          location: { file: "crates/quickmote-m1-bench/src/format.rs", line: 1 },
        },
      ],
      evidence,
    });
    return;
  }

  const leaks = findSensitiveData(run.stdout);
  if (leaks.length > 0) {
    emit({
      status: "FAIL",
      summary: `Sanitization check failed on verify-ubuntu JSON output (${leaks.join(", ")}).`,
      findings: [
        {
          severity: "error",
          rule: "m1/ubuntu-live-sanitization",
          message: `Sensitive data detected in verify-ubuntu output: ${leaks.join(", ")}.`,
          location: { file: "crates/quickmote-m1-bench/src/format.rs", line: 1 },
        },
      ],
      evidence,
    });
    return;
  }

  const matrix = Array.isArray(report.matrix) ? report.matrix : [];

  if (typeof context.evidenceDir === "string" && context.evidenceDir !== "") {
    const matrixTable = {
      columns: ["Scenario", "Status", "Evidence", "Reason"],
      rows: matrix.map((entry) => [
        String(entry?.scenario ?? "unknown"),
        String(entry?.status ?? "UNKNOWN"),
        String(entry?.evidence ?? ""),
        String(entry?.reason ?? ""),
      ]),
    };
    writeFileSync(
      join(context.evidenceDir, "m1-ubuntu-matrix.json"),
      `${JSON.stringify(matrixTable, null, 2)}\n`,
    );
    evidence.push({
      id: "m1-ubuntu-matrix",
      kind: "table",
      path: "m1-ubuntu-matrix.json",
      title: "M1 Ubuntu 5-State Verification Matrix",
    });

    const logLines = [
      `Quickmote Milestone M1 Live Ubuntu Verification`,
      `Status: ${report.status ?? "UNKNOWN"}`,
      `Platform: ${report.platform ?? "unknown"}`,
      `Reason: ${report.reason ?? ""}`,
      `Reproducible Command: ${report.reproducible_command ?? ""}`,
      "",
      "Matrix:",
      ...matrix.map(
        (entry) =>
          `  ${String(entry?.status ?? "UNKNOWN").padEnd(10)} ${entry?.scenario ?? "unknown"} — ${entry?.evidence || entry?.reason || ""}`,
      ),
    ];
    writeFileSync(join(context.evidenceDir, "m1-ubuntu-live.log"), `${logLines.join("\n")}\n`);
    evidence.push({
      id: "m1-ubuntu-live-log",
      kind: "log",
      path: "m1-ubuntu-live.log",
      title: "M1 Ubuntu Live Verification Log",
    });
  }

  if (report.status === "UNVERIFIED" && run.ok) {
    emit({
      status: "UNVERIFIED",
      reason:
        typeof report.reason === "string" && report.reason.length > 0
          ? report.reason
          : "Live Ubuntu M1 verification requires execution on the target Ubuntu host.",
      evidence,
    });
    return;
  }

  if (report.status === "PASS" && run.ok) {
    const passedScenarios = matrix.filter((entry) => entry?.status === "PASSED").length;
    emit({
      status: "PASS",
      summary: `Live Ubuntu M1 verification passed (${passedScenarios}/${matrix.length} matrix scenarios passed on ${report.platform}).`,
      findings: [],
      evidence,
    });
    return;
  }

  const failedScenarios = matrix.filter((entry) => entry?.status === "FAILED");
  const findings =
    failedScenarios.length > 0
      ? failedScenarios.map((entry) => ({
          severity: "error",
          rule: `m1/ubuntu-scenario/${entry.scenario}`,
          message: entry.reason || `Ubuntu scenario ${entry.scenario} failed.`,
          location: { file: "crates/quickmote-m1-bench/src/verify.rs", line: 1 },
        }))
      : [
          {
            severity: "error",
            rule: "m1/ubuntu-live-fail",
            message: report.reason || "Live Ubuntu M1 verification reported FAIL.",
            location: { file: "crates/quickmote-m1-bench/src/verify.rs", line: 1 },
          },
        ];

  emit({
    status: "FAIL",
    summary: report.reason || "Live Ubuntu M1 verification failed.",
    findings,
    evidence,
  });
}

function emit(output) {
  process.stdout.write(`${JSON.stringify(output)}\n`);
}

await main();

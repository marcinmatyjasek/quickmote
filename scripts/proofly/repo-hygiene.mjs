#!/usr/bin/env node
/**
 * Proofly Command Check (JSON protocol): repository hygiene guard for Quickmote.
 *
 * Verifies repository boundaries on tracked, staged, and untracked non-ignored files:
 * - No GitHub Actions workflow files (.github/workflows/) while the repo is private.
 * - Local-only requirements/handoff docs (REQUIREMENTS.md, IMPLEMENTATION_PROMPT.md) are not
 *   tracked or staged in Git.
 * - No personal home-directory paths (/Users/<name>/, /home/<name>/, C:\Users\<name>\).
 * - No obvious private Tailscale addresses/hostnames or secret tokens.
 */

import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const EXCLUDED_LOCAL_DOCS = new Set(["REQUIREMENTS.md", "IMPLEMENTATION_PROMPT.md"]);

// Build sensitive pattern tokens programmatically so this script does not trigger itself.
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

function runGit(args, cwd) {
  return execFileSync("git", args, {
    cwd,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  });
}

function listNullSeparated(args, cwd) {
  const raw = runGit(args, cwd);
  if (raw === "") return [];
  return raw.split("\0").filter((entry) => entry !== "");
}

function isLikelyBinary(buffer) {
  const sampleLength = Math.min(buffer.length, 8192);
  for (let i = 0; i < sampleLength; i += 1) {
    if (buffer[i] === 0) return true;
  }
  return false;
}

async function main() {
  const context = await readStdin();
  const cwd = process.cwd();

  let tracked;
  let staged;
  let untracked;
  try {
    tracked = listNullSeparated(["ls-files", "--cached", "-z"], cwd);
    staged = listNullSeparated(["diff", "--cached", "--name-only", "-z"], cwd);
    untracked = listNullSeparated(["ls-files", "--others", "--exclude-standard", "-z"], cwd);
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    emit({
      status: "UNVERIFIED",
      reason: `Git is unavailable for repository hygiene scan: ${message}`,
    });
    return;
  }

  const findings = [];
  const trackedOrStaged = new Set([...tracked, ...staged]);
  const allCandidateFiles = [...new Set([...tracked, ...staged, ...untracked])].sort();

  for (const file of trackedOrStaged) {
    if (EXCLUDED_LOCAL_DOCS.has(file)) {
      findings.push({
        severity: "error",
        rule: "hygiene/excluded-local-doc",
        message: `${file} is a local-only document and must stay out of Git.`,
        location: { file, line: 1 },
      });
    }
  }

  for (const file of allCandidateFiles) {
    if (file.startsWith(".github/workflows/")) {
      findings.push({
        severity: "error",
        rule: "hygiene/no-github-workflows",
        message:
          "GitHub Actions workflows are disabled while the repository is private; remove this workflow file.",
        location: { file, line: 1 },
      });
      continue;
    }

    let buffer;
    try {
      buffer = readFileSync(join(cwd, file));
    } catch {
      continue;
    }
    if (isLikelyBinary(buffer)) continue;

    const lines = buffer.toString("utf8").split(/\r?\n/);
    for (let i = 0; i < lines.length; i += 1) {
      const lineNumber = i + 1;
      const text = lines[i];

      if (MAC_PATH_RE.test(text) || LINUX_PATH_RE.test(text) || WIN_PATH_RE.test(text)) {
        findings.push({
          severity: "error",
          rule: "hygiene/machine-path",
          message:
            "Personal home-directory path found in repository file; use a portable or project-relative path.",
          location: { file, line: lineNumber },
        });
      }

      if (TAILSCALE_IP_RE.test(text) || TAILSCALE_HOST_RE.test(text)) {
        findings.push({
          severity: "error",
          rule: "hygiene/private-address",
          message: "Private Tailscale IP or tailnet hostname found; keep device addresses out of Git.",
          location: { file, line: lineNumber },
        });
      }

      if (PEM_KEY_RE.test(text) || SECRET_TOKEN_RE.test(text)) {
        findings.push({
          severity: "error",
          rule: "hygiene/secret-material",
          message: "Potential secret token or private key material found; keep credentials out of Git.",
          location: { file, line: lineNumber },
        });
      }
    }
  }

  const evidence = [];
  if (typeof context.evidenceDir === "string" && context.evidenceDir !== "") {
    const logLines = [
      `Scanned ${allCandidateFiles.length} non-ignored repository file(s).`,
      findings.length === 0
        ? "No repository hygiene issues found."
        : `${findings.length} hygiene issue(s) found:`,
      ...findings.map(
        (finding) =>
          `FAIL [${finding.rule}] ${finding.location?.file ?? ""}:${finding.location?.line ?? 1} ${finding.message}`,
      ),
    ];
    writeFileSync(join(context.evidenceDir, "repo-hygiene.log"), `${logLines.join("\n")}\n`);
    evidence.push({
      id: "repo-hygiene-log",
      kind: "log",
      path: "repo-hygiene.log",
      title: "Repository Hygiene Log",
    });
  }

  if (findings.length === 0) {
    emit({
      status: "PASS",
      summary: `Scanned ${allCandidateFiles.length} file(s); no hygiene issues found.`,
      findings: [],
      evidence,
    });
    return;
  }

  emit({
    status: "FAIL",
    summary: `${findings.length} repository hygiene ${findings.length === 1 ? "issue" : "issues"} found.`,
    findings,
    evidence,
  });
}

function emit(output) {
  process.stdout.write(`${JSON.stringify(output)}\n`);
}

await main();

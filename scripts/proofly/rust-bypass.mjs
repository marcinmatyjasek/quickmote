#!/usr/bin/env node
/**
 * Proofly Command Check (JSON protocol): Rust bypass detection on changed lines.
 *
 * Mirrors Proofly's built-in bypass philosophy for `.rs` files:
 * - Flags added `#[ignore]` / `#[ignore = ...]` attributes (skipped tests).
 * - Flags added `#[allow(...)]` / `#![allow(...)]` attributes unless accompanied by a
 *   `-- <reason>` comment on the same line or the immediately preceding comment line.
 */

import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const RUST_IGNORE_RE = /#\[\s*ignore(?:\s*=|\s*\])/;
const RUST_ALLOW_RE = /#!?\[\s*allow\s*\(/;
const REASON_COMMENT_RE = /\/\/.*(?:^|\s)--\s*\S/;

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

function parseAddedRustLines(diffText) {
  const added = [];
  let currentFile;
  let lineNumber = 0;
  let inHunk = false;

  for (const raw of diffText.split(/\r?\n/)) {
    if (raw.startsWith("diff --git ")) {
      currentFile = undefined;
      inHunk = false;
      continue;
    }
    if (raw.startsWith("+++ ")) {
      const target = raw.slice(4).trim();
      if (target === "/dev/null") {
        currentFile = undefined;
      } else {
        const unquoted =
          target.startsWith('"') && target.endsWith('"') ? target.slice(1, -1) : target;
        currentFile = unquoted.startsWith("b/") ? unquoted.slice(2) : unquoted;
      }
      inHunk = false;
      continue;
    }
    if (raw.startsWith("--- ")) continue;
    if (raw.startsWith("@@ ")) {
      const match = /\+(\d+)/.exec(raw);
      if (match !== null) {
        lineNumber = Number(match[1]);
        inHunk = true;
      }
      continue;
    }
    if (!inHunk || currentFile === undefined || !currentFile.endsWith(".rs")) continue;
    if (raw.startsWith("+")) {
      added.push({ file: currentFile, line: lineNumber, text: raw.slice(1) });
      lineNumber += 1;
    } else if (raw.startsWith(" ")) {
      lineNumber += 1;
    }
  }
  return added;
}

function readFileLines(cwd, file) {
  try {
    return readFileSync(join(cwd, file), "utf8").split(/\r?\n/);
  } catch {
    return undefined;
  }
}

function hasReasonComment(fileLines, lineNumber, text) {
  if (REASON_COMMENT_RE.test(text)) return true;
  if (fileLines === undefined) return false;
  const previous = fileLines[lineNumber - 2];
  if (previous === undefined) return false;
  return /^\s*\/\//.test(previous) && REASON_COMMENT_RE.test(previous);
}

async function main() {
  const context = await readStdin();
  const cwd = process.cwd();

  let addedLines = [];
  try {
    const contextDiff = typeof context.git?.diff === "string" ? context.git.diff : "";
    if (contextDiff !== "") {
      addedLines = parseAddedRustLines(contextDiff);
    } else {
      const stagedDiff = runGit(["diff", "--cached", "--unified=0", "--", "*.rs"], cwd);
      const unstagedDiff = runGit(["diff", "--unified=0", "--", "*.rs"], cwd);
      addedLines = [
        ...parseAddedRustLines(stagedDiff),
        ...parseAddedRustLines(unstagedDiff),
      ];
    }

    // Also include untracked non-ignored .rs files so new Rust files are checked before commit.
    const untrackedRaw = runGit(
      ["ls-files", "--others", "--exclude-standard", "-z", "--", "*.rs"],
      cwd,
    );
    const untrackedFiles = untrackedRaw === "" ? [] : untrackedRaw.split("\0").filter(Boolean);
    const seen = new Set(addedLines.map((entry) => `${entry.file}:${entry.line}`));
    for (const file of untrackedFiles) {
      const lines = readFileLines(cwd, file) ?? [];
      for (let i = 0; i < lines.length; i += 1) {
        const key = `${file}:${i + 1}`;
        if (seen.has(key)) continue;
        seen.add(key);
        addedLines.push({ file, line: i + 1, text: lines[i] });
      }
    }
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    emit({
      status: "UNVERIFIED",
      reason: `Git is unavailable for Rust bypass scan: ${message}`,
    });
    return;
  }

  const fileLineCache = new Map();
  const findings = [];
  for (const entry of addedLines) {
    const trimmed = entry.text.trim();
    if (trimmed.startsWith("//")) continue;

    if (RUST_IGNORE_RE.test(trimmed)) {
      findings.push({
        severity: "error",
        rule: "rust-bypass/test-ignore",
        message: "Test skipped with #[ignore]; keep tests executable or gate by platform cfg.",
        location: { file: entry.file, line: entry.line },
      });
    }

    if (RUST_ALLOW_RE.test(trimmed)) {
      if (!fileLineCache.has(entry.file)) {
        fileLineCache.set(entry.file, readFileLines(cwd, entry.file));
      }
      if (!hasReasonComment(fileLineCache.get(entry.file), entry.line, entry.text)) {
        findings.push({
          severity: "error",
          rule: "rust-bypass/unexplained-allow",
          message:
            "#[allow(...)] without a `-- reason` comment (same line or immediately preceding comment line).",
          location: { file: entry.file, line: entry.line },
        });
      }
    }
  }

  const evidence = [];
  if (typeof context.evidenceDir === "string" && context.evidenceDir !== "") {
    const logLines = [
      `Scanned ${addedLines.length} added Rust line(s).`,
      findings.length === 0
        ? "No Rust bypasses found."
        : `${findings.length} Rust bypass(es) found:`,
      ...findings.map(
        (finding) =>
          `FAIL [${finding.rule}] ${finding.location?.file ?? ""}:${finding.location?.line ?? 1} ${finding.message}`,
      ),
    ];
    writeFileSync(join(context.evidenceDir, "rust-bypass.log"), `${logLines.join("\n")}\n`);
    evidence.push({
      id: "rust-bypass-log",
      kind: "log",
      path: "rust-bypass.log",
      title: "Rust Bypass Scan Log",
    });
  }

  if (findings.length === 0) {
    emit({
      status: "PASS",
      summary:
        addedLines.length === 0
          ? "No added Rust lines in diff."
          : `Scanned ${addedLines.length} added Rust line(s); no bypasses found.`,
      findings: [],
      evidence,
    });
    return;
  }

  emit({
    status: "FAIL",
    summary: `${findings.length} Rust ${findings.length === 1 ? "bypass" : "bypasses"} found.`,
    findings,
    evidence,
  });
}

function emit(output) {
  process.stdout.write(`${JSON.stringify(output)}\n`);
}

await main();

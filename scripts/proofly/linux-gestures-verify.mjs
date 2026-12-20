#!/usr/bin/env node
/**
 * Proofly Command Check (JSON protocol): Linux-to-macOS trackpad gestures verification.
 *
 * Verifies the end-to-end Linux viewer -> QM3T -> quickmote-m2 -> macOS host gesture pipeline:
 * 1. Linux evdev touchpad state machine (2-slot/semi-MT held BTN_TOOL_TRIPLETAP/QUADTAP,
 *    initial ABS_MT_SLOT, pre-tracking coordinates, EVIOCGRAB failure rollback, touchscreen
 *    exclusion, and numeric event-node sorting).
 * 2. Linux GTK4 gesture synthesis (pinch/swipe baseline anchor prepending when update arrives
 *    without begin, CAPTURE-phase legacy swipe+pinch handling, and fullscreen evdev activation).
 * 3. macOS host gesture planning (3/4-finger Mission Control/App Exposé/Spaces chords, 2-finger
 *    Cmd+=/Cmd- zoom, and staggered 4->3 finger lift non-double-fire).
 * 4. Cross-language end-to-end Python -> QM3T binary wire -> Rust quickmote-m2 ->
 *    quickmote-protocol -> MacOsEventPlanner contract.
 * 5. Localized EN/PL Linux viewer HUD and desktop app Diagnostics touchpad gesture status and
 *    actionable /dev/input + /dev/uinput permission guidance.
 * 6. Honest boundary reporting: live physical Ubuntu touchpad -> Tailscale -> macOS WindowServer
 *    remains UNVERIFIED on single-host runs.
 */

import { spawnSync } from "node:child_process";
import { writeFileSync } from "node:fs";
import { join } from "node:path";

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

function runCommand(cmd, args, cwd, envOverrides = {}) {
  const res = spawnSync(cmd, args, {
    cwd,
    env: { ...process.env, ...envOverrides },
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
    maxBuffer: 16 * 1024 * 1024,
  });
  return {
    ok: res.status === 0 && !res.error,
    stdout: typeof res.stdout === "string" ? res.stdout : "",
    stderr: typeof res.stderr === "string" ? res.stderr : res.error ? String(res.error) : "",
    exitCode: typeof res.status === "number" ? res.status : 1,
  };
}

function emit(payload) {
  process.stdout.write(`${JSON.stringify(payload, null, 2)}\n`);
}

async function main() {
  const context = await readStdin();
  const rootDir = context.rootDir || process.cwd();
  const linuxViewerDir = join(rootDir, "apps", "linux-viewer");

  const findings = [];
  const scenarios = [];
  const rows = [];

  function pushScenario({ name, title, file, line, passed, target, step, criterionIds = [] }) {
    const status = passed ? "PASS" : "FAIL";
    scenarios.push({
      scenario: name,
      title,
      file,
      line,
      status,
      attempts: [status],
      executedAssertions: [
        {
          title: `expect(${target}).toEqual(true)`,
          matcher: "toEqual",
          expected: "true",
          target,
          passed,
          weak: false,
          step,
          criterionIds,
          file,
          line,
        },
      ],
    });
  }

  // 1. Linux viewer Python TDD suite for evdev 2-slot/multi-slot, fullscreen policy, GTK4 anchor synthesis, and HUD diagnostics
  const pyViewer = runCommand(
    "python3",
    ["-m", "unittest", "test_viewer_core.TestLinuxToMacTrackpadGestures", "-v"],
    rootDir,
    { PYTHONPATH: linuxViewerDir },
  );
  const pyViewerCombined = `${pyViewer.stdout}\n${pyViewer.stderr}`;
  const pyViewerPassed =
    pyViewer.ok &&
    pyViewerCombined.includes(
      "test_evdev_tracker_handles_two_slot_touchpad_with_held_tripletap_and_quadtap",
    ) &&
    pyViewerCombined.includes(
      "test_evdev_tracker_initial_slot_pre_tracking_coords_and_grab_failure_rollback",
    ) &&
    pyViewerCombined.includes(
      "test_touchpad_synthesizer_prepends_anchor_when_update_arrives_without_begin",
    ) &&
    pyViewerCombined.includes(
      "test_evdev_activation_policy_supports_fullscreen_and_hud_diagnostics_en_pl",
    );

  // 2. Rust macOS host planner tests + end-to-end Python -> QM3T -> Rust -> MacOsEventPlanner contract
  const rustMacInput = runCommand(
    "cargo",
    ["test", "-p", "quickmote-input", "--test", "macos_input_tests"],
    rootDir,
  );
  const rustPipe = runCommand(
    "cargo",
    ["test", "-p", "quickmote-m2", "--test", "input_pipe_tests"],
    rootDir,
  );
  const rustPipelinePassed =
    rustMacInput.ok &&
    rustMacInput.stdout.includes(
      "planner_does_not_double_fire_swipe_when_finger_count_changes_during_staggered_lift ... ok",
    ) &&
    rustPipe.ok &&
    rustPipe.stdout.includes(
      "linux_evdev_and_gtk_gestures_flow_end_to_end_through_qm3t_to_macos_planner ... ok",
    );

  const pipelineAllPassed = pyViewerPassed && rustPipelinePassed;
  pushScenario({
    name: "linux-gestures-end-to-end-pipeline",
    title:
      "[#goal-21] Verify 2-slot & multi-slot evdev capture, fullscreen policy, GTK4 anchor synthesis, and macOS staggered-lift planning",
    file: "crates/quickmote-m2/tests/input_pipe_tests.rs",
    line: 539,
    passed: pipelineAllPassed,
    target: "linuxGestures.endToEndPipelinePassed",
    step: "Run Linux evdev/GTK4 gesture tests, macOS staggered-lift planner tests, and end-to-end Python->QM3T->Rust->MacOsEventPlanner wire test",
    criterionIds: ["goal-21"],
  });
  if (pipelineAllPassed) {
    rows.push([
      "Linux evdev/GTK4 -> QM3T -> macOS planner",
      "PASS",
      "2-slot BTN_TOOL_*TAP, fullscreen policy, pinch/swipe anchor synthesis, staggered-lift dedupe, and Python->Rust QM3T contract verified",
    ]);
  } else {
    findings.push({
      severity: "error",
      rule: "linux-gestures/pipeline",
      message: "Linux-to-macOS trackpad gesture pipeline TDD tests failed",
      location: { file: "crates/quickmote-m2/tests/input_pipe_tests.rs", line: 539 },
    });
    rows.push(["Linux evdev/GTK4 -> QM3T -> macOS planner", "FAIL", "See findings"]);
  }

  // 3. Linux desktop app + viewer diagnostics EN/PL touchpad status & permission visibility
  const pyApp = runCommand(
    "python3",
    [
      "-m",
      "unittest",
      "test_app_core.TestAppCliAndSelfTest.test_touchpad_diagnostics_strings_and_formatter_en_pl",
      "-v",
    ],
    rootDir,
    { PYTHONPATH: linuxViewerDir },
  );
  const viewerSelfTest = runCommand(
    "python3",
    ["apps/linux-viewer/quickmote_linux_viewer.py", "--self-test"],
    rootDir,
  );
  const appSelfTest = runCommand(
    "python3",
    ["apps/linux-viewer/quickmote_linux_app.py", "--self-test"],
    rootDir,
  );
  const diagnosticsPassed =
    pyViewerPassed &&
    pyApp.ok &&
    viewerSelfTest.ok &&
    viewerSelfTest.stdout.includes("SELF_TEST_OK") &&
    appSelfTest.ok &&
    appSelfTest.stdout.includes("SELF_TEST_OK");

  pushScenario({
    name: "linux-gestures-diagnostics-en-pl",
    title:
      "[#goal-22] Verify Linux viewer HUD and desktop app Diagnostics surface EN/PL touchpad capture status and permission guidance",
    file: "apps/linux-viewer/test_app_core.py",
    line: 1053,
    passed: diagnosticsPassed,
    target: "linuxGestures.diagnosticsEnPlPassed",
    step: "Verify localized EN/PL touchpad gesture status in Linux viewer HUD and desktop app Diagnostics plus offline self-tests",
    criterionIds: ["goal-22"],
  });
  if (diagnosticsPassed) {
    rows.push([
      "Linux HUD & desktop app EN/PL gesture diagnostics",
      "PASS",
      "HUD and Diagnostics surface uinput-proxy, grab-fallback, and /dev/input permission command in EN & PL; both --self-test suites pass",
    ]);
  } else {
    findings.push({
      severity: "error",
      rule: "linux-gestures/diagnostics",
      message: "Linux viewer HUD or desktop app touchpad gesture diagnostics tests failed",
      location: { file: "apps/linux-viewer/test_app_core.py", line: 1053 },
    });
    rows.push([
      "Linux HUD & desktop app EN/PL gesture diagnostics",
      "FAIL",
      "See findings",
    ]);
  }

  // 4. Honest cross-host boundary record
  rows.push([
    "Live Ubuntu physical touchpad -> Tailscale -> macOS WindowServer",
    "UNVERIFIED",
    "Requires live dual-host Ubuntu Wayland + macOS session; local check verifies production Python/Rust capture, wire framing, and macOS event planning only",
  ]);

  const evidence = [];
  if (context.evidenceDir) {
    writeFileSync(
      join(context.evidenceDir, "linux-gestures-matrix.json"),
      `${JSON.stringify({ columns: ["Check", "Status", "Observed Details"], rows }, null, 2)}\n`,
    );
    evidence.push({
      id: "linux-gestures-matrix",
      kind: "table",
      path: "linux-gestures-matrix.json",
      title: "Linux-to-macOS Trackpad Gestures Verification Matrix",
    });

    const logBody = [
      "Quickmote Linux-to-macOS Trackpad Gestures Verification",
      ...rows.map(([name, status, details]) => `  ${status.padEnd(10)} ${name}: ${details}`),
    ].join("\n");
    writeFileSync(join(context.evidenceDir, "linux-gestures-verify.log"), `${logBody}\n`);
    evidence.push({
      id: "linux-gestures-log",
      kind: "log",
      path: "linux-gestures-verify.log",
      title: "Linux-to-macOS Trackpad Gestures Log",
    });
  }

  const passedCount = scenarios.filter((s) => s.status === "PASS").length;
  if (findings.length === 0) {
    emit({
      status: "PASS",
      summary: `Verified ${passedCount}/${scenarios.length} Linux-to-macOS trackpad gesture checks (live dual-host Ubuntu -> macOS honestly marked UNVERIFIED).`,
      findings: [],
      evidence,
      scenarios,
    });
    return;
  }

  emit({
    status: "FAIL",
    summary: `Linux-to-macOS trackpad gesture verification failed (${passedCount}/${scenarios.length} scenarios passed).`,
    findings,
    evidence,
    scenarios,
  });
}

main().catch((error) => {
  emit({
    status: "FAIL",
    summary: "Linux-to-macOS trackpad gesture verification script crashed.",
    findings: [
      {
        severity: "error",
        rule: "linux-gestures/script-error",
        message: String(error?.stack || error),
        location: { file: "scripts/proofly/linux-gestures-verify.mjs", line: 1 },
      },
    ],
    evidence: [],
    scenarios: [],
  });
});

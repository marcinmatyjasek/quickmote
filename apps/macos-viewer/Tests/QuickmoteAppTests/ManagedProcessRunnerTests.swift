import Darwin
import Foundation
import QuickmoteAppCore
import XCTest

final class ManagedProcessRunnerTests: XCTestCase {
    private func assertProcessGone(_ pid: pid_t, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertGreaterThan(pid, 0, "Expected valid spawned PID", file: file, line: line)
        let rc = Darwin.kill(pid, 0)
        XCTAssertNotEqual(rc, 0, "Expected process \(pid) to no longer exist", file: file, line: line)
        XCTAssertEqual(errno, ESRCH, "Expected ESRCH for terminated process \(pid)", file: file, line: line)
    }

    private func waitForLine(from handle: FileHandle, timeout: TimeInterval = 2.0) -> String? {
        let box = LineBox()
        let sem = DispatchSemaphore(value: 0)
        DispatchQueue.global(qos: .userInitiated).async {
            var accumulated = Data()
            while true {
                let chunk = handle.availableData
                if chunk.isEmpty {
                    break
                }
                accumulated.append(chunk)
                if let nl = accumulated.firstIndex(of: 0x0A) {
                    box.line = String(decoding: accumulated[..<nl], as: UTF8.self)
                    break
                }
            }
            sem.signal()
        }
        guard sem.wait(timeout: .now() + timeout) == .success else { return nil }
        return box.line
    }

    func testRunSynchronouslyInjectsParentPidAndCapturesOutput() throws {
        let tracker = ManagedProcessTracker()
        let output = try ManagedProcessRunner.runSynchronously(
            executable: "/usr/bin/env",
            arguments: [],
            extraEnvironment: ["QUICKMOTE_TEST_MARKER": "ok"],
            timeoutSeconds: 5.0,
            tracker: tracker
        )

        XCTAssertEqual(output.exitCode, 0)
        XCTAssertEqual(tracker.activeCount, 0)

        let expectedParentPid = String(ProcessInfo.processInfo.processIdentifier)
        let lines = output.stdout.split(separator: "\n").map(String.init)
        XCTAssertTrue(
            lines.contains("QUICKMOTE_PARENT_PID=\(expectedParentPid)"),
            "Expected QUICKMOTE_PARENT_PID=\(expectedParentPid) in child env, got: \(lines.filter { $0.contains("QUICKMOTE") })"
        )
        XCTAssertTrue(lines.contains("QUICKMOTE_TEST_MARKER=ok"))
    }

    func testRunSynchronouslyPreservesExplicitParentPidOverride() throws {
        let output = try ManagedProcessRunner.runSynchronously(
            executable: "/usr/bin/env",
            arguments: [],
            extraEnvironment: ["QUICKMOTE_PARENT_PID": "424242"],
            timeoutSeconds: 5.0
        )

        XCTAssertEqual(output.exitCode, 0)
        let lines = output.stdout.split(separator: "\n").map(String.init)
        XCTAssertTrue(lines.contains("QUICKMOTE_PARENT_PID=424242"))
    }

    func testRunSynchronouslyKillsAndReapsHangingProcessOnTimeout() throws {
        let tracker = ManagedProcessTracker()
        let pidFile = FileManager.default.temporaryDirectory
            .appendingPathComponent("quickmote-timeout-pid-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: pidFile) }

        // `exec /bin/sleep 30` replaces /bin/sh in-place with /bin/sleep 30 under the exact same PID.
        let startedAt = ProcessInfo.processInfo.systemUptime
        XCTAssertThrowsError(
            try ManagedProcessRunner.runSynchronously(
                executable: "/bin/sh",
                arguments: ["-c", "echo $$ > \"$1\"; exec /bin/sleep 30", "_", pidFile.path],
                timeoutSeconds: 0.25,
                tracker: tracker
            )
        ) { error in
            guard case ManagedProcessError.timedOut(_, let seconds) = error else {
                XCTFail("Expected ManagedProcessError.timedOut, got \(error)")
                return
            }
            XCTAssertEqual(seconds, 0.25, accuracy: 0.001)
        }
        let elapsed = ProcessInfo.processInfo.systemUptime - startedAt
        XCTAssertLessThan(elapsed, 1.5, "Timed-out process should be killed and reaped quickly")
        XCTAssertEqual(tracker.activeCount, 0)

        let rawPid = try String(contentsOf: pidFile, encoding: .utf8)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let pid = try XCTUnwrap(pid_t(rawPid))
        assertProcessGone(pid)

        // Also verify direct /bin/sleep 30 invocation times out cleanly within <1.5s.
        let directStart = ProcessInfo.processInfo.systemUptime
        XCTAssertThrowsError(
            try ManagedProcessRunner.runSynchronously(
                executable: "/bin/sleep",
                arguments: ["30"],
                timeoutSeconds: 0.25,
                tracker: tracker
            )
        ) { error in
            guard case ManagedProcessError.timedOut = error else {
                XCTFail("Expected ManagedProcessError.timedOut, got \(error)")
                return
            }
        }
        XCTAssertLessThan(ProcessInfo.processInfo.systemUptime - directStart, 1.5)
        XCTAssertEqual(tracker.activeCount, 0)
    }

    func testTrackerTerminateAllEscalatesAndReapsTrackedChildren() throws {
        let tracker = ManagedProcessTracker()

        // Child 1: normal `/bin/sleep 30` (exits on SIGTERM).
        let normalSleep = Process()
        normalSleep.executableURL = URL(fileURLWithPath: "/bin/sleep")
        normalSleep.arguments = ["30"]
        tracker.register(normalSleep)
        try normalSleep.run()
        let normalPid = normalSleep.processIdentifier

        // Child 2: stubborn child ignoring SIGTERM and spawning a grandchild sleep.
        let stubborn = Process()
        stubborn.executableURL = URL(fileURLWithPath: "/bin/sh")
        stubborn.arguments = ["-c", "trap '' TERM; /bin/sleep 30 & child=$!; echo $child; wait $child"]
        let stubbornOut = Pipe()
        stubborn.standardOutput = stubbornOut
        tracker.register(stubborn)
        try stubborn.run()
        let stubbornPid = stubborn.processIdentifier

        let grandchildLine = try XCTUnwrap(waitForLine(from: stubbornOut.fileHandleForReading))
        let grandchildPid = try XCTUnwrap(pid_t(grandchildLine.trimmingCharacters(in: .whitespacesAndNewlines)))

        XCTAssertEqual(tracker.activeCount, 2)
        XCTAssertEqual(Darwin.kill(normalPid, 0), 0)
        XCTAssertEqual(Darwin.kill(stubbornPid, 0), 0)
        XCTAssertEqual(Darwin.kill(grandchildPid, 0), 0)

        let startedAt = ProcessInfo.processInfo.systemUptime
        tracker.terminateAll(graceSeconds: 0.2)
        let elapsed = ProcessInfo.processInfo.systemUptime - startedAt

        XCTAssertLessThan(elapsed, 1.5)
        XCTAssertEqual(tracker.activeCount, 0)
        XCTAssertFalse(normalSleep.isRunning)
        XCTAssertFalse(stubborn.isRunning)
        assertProcessGone(normalPid)
        assertProcessGone(stubbornPid)
        assertProcessGone(grandchildPid)
    }

    func testTerminateGracefullyEscalatesStubbornSigintIgnoringChild() throws {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/sh")
        process.arguments = ["-c", "trap '' INT; /bin/sleep 30 & child=$!; echo $child; wait $child"]
        let stdoutPipe = Pipe()
        process.standardOutput = stdoutPipe

        try process.run()
        let pid = process.processIdentifier
        let grandchildLine = try XCTUnwrap(waitForLine(from: stdoutPipe.fileHandleForReading))
        let grandchildPid = try XCTUnwrap(pid_t(grandchildLine.trimmingCharacters(in: .whitespacesAndNewlines)))

        XCTAssertEqual(Darwin.kill(pid, 0), 0)
        XCTAssertEqual(Darwin.kill(grandchildPid, 0), 0)

        let startedAt = ProcessInfo.processInfo.systemUptime
        ManagedProcessRunner.terminateGracefully([process], initialSignal: SIGINT, graceSeconds: 0.2)
        let elapsed = ProcessInfo.processInfo.systemUptime - startedAt

        XCTAssertGreaterThanOrEqual(elapsed, 0.18, "Should wait graceSeconds when child ignores SIGINT")
        XCTAssertLessThan(elapsed, 1.5, "Should escalate past SIGINT and kill child within 1.5s")
        XCTAssertFalse(process.isRunning)
        assertProcessGone(pid)
        assertProcessGone(grandchildPid)
    }

    func testTerminateGracefullyEscalatesToSigkillWhenChildIgnoresSigintAndSigterm() throws {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/sh")
        process.arguments = ["-c", "trap '' INT TERM; /bin/sleep 30 & child=$!; echo $child; wait $child"]
        let stdoutPipe = Pipe()
        process.standardOutput = stdoutPipe

        try process.run()
        let pid = process.processIdentifier
        let grandchildLine = try XCTUnwrap(waitForLine(from: stdoutPipe.fileHandleForReading))
        let grandchildPid = try XCTUnwrap(pid_t(grandchildLine.trimmingCharacters(in: .whitespacesAndNewlines)))

        XCTAssertEqual(Darwin.kill(pid, 0), 0)
        XCTAssertEqual(Darwin.kill(grandchildPid, 0), 0)

        let startedAt = ProcessInfo.processInfo.systemUptime
        ManagedProcessRunner.terminateGracefully([process], initialSignal: SIGINT, graceSeconds: 0.2)
        let elapsed = ProcessInfo.processInfo.systemUptime - startedAt

        XCTAssertGreaterThanOrEqual(elapsed, 0.42, "Should wait SIGINT grace (0.2s) + SIGTERM grace (0.25s) before SIGKILL")
        XCTAssertLessThan(elapsed, 1.5, "Should SIGKILL stubborn child and grandchild within 1.5s")
        XCTAssertFalse(process.isRunning)
        assertProcessGone(pid)
        assertProcessGone(grandchildPid)
    }

    func testTerminateAllAndCloseTerminatesInFlightRunnerAndBlocksNewLaunches() throws {
        let tracker = ManagedProcessTracker()
        let started = DispatchSemaphore(value: 0)
        let finished = DispatchSemaphore(value: 0)
        let outputBox = OutputBox()

        DispatchQueue.global(qos: .userInitiated).async {
            started.signal()
            do {
                let output = try ManagedProcessRunner.runSynchronously(
                    executable: "/bin/sleep",
                    arguments: ["30"],
                    timeoutSeconds: 15.0,
                    tracker: tracker
                )
                outputBox.output = output
            } catch {
                outputBox.error = error
            }
            finished.signal()
        }

        XCTAssertEqual(started.wait(timeout: .now() + 2.0), .success)
        let deadline = ProcessInfo.processInfo.systemUptime + 2.0
        while tracker.activeCount == 0 && ProcessInfo.processInfo.systemUptime < deadline {
            Thread.sleep(forTimeInterval: 0.01)
        }
        XCTAssertEqual(tracker.activeCount, 1)

        let killStart = ProcessInfo.processInfo.systemUptime
        tracker.terminateAllAndClose(graceSeconds: 0.25)
        XCTAssertEqual(finished.wait(timeout: .now() + 2.0), .success)
        XCTAssertLessThan(ProcessInfo.processInfo.systemUptime - killStart, 1.5)
        XCTAssertEqual(tracker.activeCount, 0)

        // Subsequent runs against a closed tracker must fail immediately without spawning.
        XCTAssertThrowsError(
            try ManagedProcessRunner.runSynchronously(
                executable: "/bin/echo",
                arguments: ["should-not-run"],
                timeoutSeconds: 5.0,
                tracker: tracker
            )
        ) { error in
            guard case ManagedProcessError.cancelled = error else {
                XCTFail("Expected ManagedProcessError.cancelled, got \(error)")
                return
            }
        }
    }
}

private final class LineBox: @unchecked Sendable {
    var line: String?
}

private final class OutputBox: @unchecked Sendable {
    var output: ProcessOutput?
    var error: Error?
}

import Darwin
import Foundation

/// Raw stdout/stderr result of a short-lived `Process` execution.
public struct ProcessOutput: Equatable, Sendable {
    public let exitCode: Int32
    public let stdout: String
    public let stderr: String

    public init(exitCode: Int32, stdout: String, stderr: String) {
        self.exitCode = exitCode
        self.stdout = stdout
        self.stderr = stderr
    }
}

/// Errors raised by `ManagedProcessRunner` when enforcing timeouts or shutdown cancellation.
public enum ManagedProcessError: Error, LocalizedError, Equatable, Sendable {
    case timedOut(executable: String, timeoutSeconds: TimeInterval)
    case cancelled(executable: String)

    public var errorDescription: String? {
        switch self {
        case .timedOut(let executable, let timeoutSeconds):
            let name = URL(fileURLWithPath: executable).lastPathComponent
            return String(format: "Process '%@' timed out after %.1fs.", name, timeoutSeconds)
        case .cancelled(let executable):
            let name = URL(fileURLWithPath: executable).lastPathComponent
            return "Process '\(name)' was cancelled during shutdown."
        }
    }
}

/// Thread-safe registry of active child `Process` instances so every in-flight
/// subprocess can be cleanly terminated and reaped on shutdown.
public final class ManagedProcessTracker: @unchecked Sendable {
    private let lock = NSLock()
    private var processes: [ObjectIdentifier: Process] = [:]
    private var isClosed: Bool = false

    public init() {}

    /// Number of currently tracked processes.
    public var activeCount: Int {
        lock.lock()
        defer { lock.unlock() }
        return processes.count
    }

    /// Registers an active or about-to-launch `Process`.
    public func register(_ process: Process) {
        lock.lock()
        processes[ObjectIdentifier(process)] = process
        lock.unlock()
    }

    /// Unregisters a `Process` once it has exited or failed to launch.
    public func unregister(_ process: Process) {
        lock.lock()
        processes.removeValue(forKey: ObjectIdentifier(process))
        lock.unlock()
    }

    /// Atomically checks whether the tracker is still open, registers `process`, and runs it.
    /// Returns `false` without spawning if the tracker has been closed for shutdown.
    internal func registerAndRunIfOpen(_ process: Process) throws -> Bool {
        lock.lock()
        if isClosed {
            lock.unlock()
            return false
        }
        let id = ObjectIdentifier(process)
        processes[id] = process
        do {
            try process.run()
            lock.unlock()
            return true
        } catch {
            processes.removeValue(forKey: id)
            lock.unlock()
            throw error
        }
    }

    /// Snapshots and removes all currently tracked processes, optionally closing the tracker
    /// so no further processes can launch through it.
    public func drainProcesses(closeTracker: Bool = false) -> [Process] {
        lock.lock()
        if closeTracker {
            isClosed = true
        }
        let snapshot = Array(processes.values)
        processes.removeAll()
        lock.unlock()
        return snapshot
    }

    /// Terminates and reaps all currently tracked processes (`SIGTERM` -> grace -> `SIGKILL` -> `waitUntilExit`).
    public func terminateAll(graceSeconds: TimeInterval = 0.4) {
        let snapshot = drainProcesses(closeTracker: false)
        ManagedProcessRunner.terminateGracefully(
            snapshot,
            initialSignal: SIGTERM,
            graceSeconds: graceSeconds
        )
    }

    /// Marks the tracker closed so no new processes can launch through it, then terminates
    /// and reaps all currently tracked processes.
    public func terminateAllAndClose(graceSeconds: TimeInterval = 0.4) {
        let snapshot = drainProcesses(closeTracker: true)
        ManagedProcessRunner.terminateGracefully(
            snapshot,
            initialSignal: SIGTERM,
            graceSeconds: graceSeconds
        )
    }
}

/// Safe process execution and graceful-to-forced termination helpers that prevent
/// orphaned child processes, pipe deadlocks, and unbounded hangs.
public enum ManagedProcessRunner {
    public static let parentPidEnvironmentKey = "QUICKMOTE_PARENT_PID"

    /// Builds a child process environment from `base`, overlaid with `extra`, and always
    /// injects `QUICKMOTE_PARENT_PID` with the current process PID unless explicitly set in `extra`.
    public static func childEnvironment(
        base: [String: String] = ProcessInfo.processInfo.environment,
        extra: [String: String]? = nil,
        parentPid: Int32 = ProcessInfo.processInfo.processIdentifier
    ) -> [String: String] {
        var merged = base
        if let extra {
            for (key, value) in extra {
                merged[key] = value
            }
        }
        if let explicit = extra?[parentPidEnvironmentKey], !explicit.isEmpty {
            merged[parentPidEnvironmentKey] = explicit
        } else {
            merged[parentPidEnvironmentKey] = String(parentPid)
        }
        return merged
    }

    /// Runs a short-lived subprocess synchronously while concurrently draining stdout/stderr,
    /// injecting `QUICKMOTE_PARENT_PID`, tracking it in `tracker`, and enforcing `timeoutSeconds`.
    public static func runSynchronously(
        executable: String,
        arguments: [String],
        input: String? = nil,
        extraEnvironment: [String: String]? = nil,
        timeoutSeconds: TimeInterval = 15.0,
        tracker: ManagedProcessTracker? = nil
    ) throws -> ProcessOutput {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: executable)
        process.arguments = arguments
        process.environment = childEnvironment(extra: extraEnvironment)

        let stdoutPipe = Pipe()
        let stderrPipe = Pipe()
        process.standardOutput = stdoutPipe
        process.standardError = stderrPipe

        var stdinPipe: Pipe?
        var deferredInputData: Data?
        if let input {
            let pipe = Pipe()
            process.standardInput = pipe
            stdinPipe = pipe
            let payload = Data((input + "\n").utf8)
            if payload.count <= 16_384 {
                try pipe.fileHandleForWriting.write(contentsOf: payload)
                try pipe.fileHandleForWriting.close()
            } else {
                deferredInputData = payload
            }
        }

        let exitSemaphore = DispatchSemaphore(value: 0)
        process.terminationHandler = { _ in
            exitSemaphore.signal()
        }

        if let tracker {
            let launched = try tracker.registerAndRunIfOpen(process)
            guard launched else {
                process.terminationHandler = nil
                throw ManagedProcessError.cancelled(executable: executable)
            }
        } else {
            try process.run()
        }

        defer {
            tracker?.unregister(process)
        }

        if let stdinPipe, let deferredInputData {
            DispatchQueue.global(qos: .userInitiated).async {
                try? stdinPipe.fileHandleForWriting.write(contentsOf: deferredInputData)
                try? stdinPipe.fileHandleForWriting.close()
            }
        }

        // Read stdout and stderr concurrently to avoid pipe deadlocks on large outputs.
        let readerGroup = DispatchGroup()
        let stdoutBox = DataBox()
        let stderrBox = DataBox()

        readerGroup.enter()
        DispatchQueue.global(qos: .userInitiated).async {
            stdoutBox.data = stdoutPipe.fileHandleForReading.readDataToEndOfFile()
            readerGroup.leave()
        }

        readerGroup.enter()
        DispatchQueue.global(qos: .userInitiated).async {
            stderrBox.data = stderrPipe.fileHandleForReading.readDataToEndOfFile()
            readerGroup.leave()
        }

        let effectiveTimeout = max(0.0, timeoutSeconds)
        let waitResult = exitSemaphore.wait(timeout: .now() + effectiveTimeout)

        if waitResult == .timedOut {
            let pid = process.processIdentifier
            let preDescendants = descendantPids(of: pid)

            if process.isRunning && pid > 0 {
                process.terminate()
            }

            let termWait = exitSemaphore.wait(timeout: .now() + 0.3)
            if termWait == .timedOut || process.isRunning {
                let allDescendants = Set(preDescendants).union(descendantPids(of: pid))
                forceKill(pid: pid, descendants: Array(allDescendants))
            }

            process.waitUntilExit()

            // Ensure reader threads exit cleanly (also reap any stubborn grandchildren still holding pipes).
            if readerGroup.wait(timeout: .now() + 0.2) == .timedOut {
                forceKillSurvivingDescendants(preDescendants, expectedParentPid: pid)
                _ = readerGroup.wait(timeout: .now() + 0.5)
            }

            throw ManagedProcessError.timedOut(
                executable: executable,
                timeoutSeconds: timeoutSeconds
            )
        }

        process.waitUntilExit()
        readerGroup.wait()

        return ProcessOutput(
            exitCode: process.terminationStatus,
            stdout: String(decoding: stdoutBox.data, as: UTF8.self),
            stderr: String(decoding: stderrBox.data, as: UTF8.self)
        )
    }

    /// Gracefully terminates a set of `Process` instances in parallel:
    /// 1. Sends `initialSignal` (default `SIGINT`) to all still-running processes.
    /// 2. Polls every 25ms up to `graceSeconds` so children can run full graceful cleanup.
    /// 3. For any still alive: sends `SIGTERM` (unless `initialSignal == SIGTERM`), waits up to `0.25s`,
    ///    then escalates to `SIGKILL` (including any living descendants).
    /// 4. Reaps all launched processes via `waitUntilExit()`.
    public static func terminateGracefully(
        _ processes: [Process],
        initialSignal: Int32 = SIGINT,
        graceSeconds: TimeInterval = 1.2
    ) {
        var seen = Set<ObjectIdentifier>()
        var launched: [Process] = []
        for proc in processes {
            let id = ObjectIdentifier(proc)
            if seen.insert(id).inserted && proc.processIdentifier > 0 {
                launched.append(proc)
            }
        }
        guard !launched.isEmpty else { return }

        var running: [Process] = []
        for proc in launched where proc.isRunning {
            let pid = proc.processIdentifier
            if pid > 0 {
                _ = Darwin.kill(pid, initialSignal)
                running.append(proc)
            }
        }

        if !running.isEmpty {
            waitUntilAllExit(running, maxWait: max(0.0, graceSeconds), pollInterval: 0.025)
        }

        let stillAlive = running.filter { $0.isRunning }
        if !stillAlive.isEmpty {
            var descendantsByPid: [pid_t: [pid_t]] = [:]
            for proc in stillAlive {
                let pid = proc.processIdentifier
                if pid > 0 {
                    descendantsByPid[pid] = descendantPids(of: pid)
                }
            }

            if initialSignal != SIGTERM {
                for proc in stillAlive where proc.isRunning {
                    let pid = proc.processIdentifier
                    if pid > 0 {
                        _ = Darwin.kill(pid, SIGTERM)
                    }
                }
                waitUntilAllExit(stillAlive, maxWait: 0.25, pollInterval: 0.025)
            }

            for proc in stillAlive {
                let pid = proc.processIdentifier
                let previousDescendants = descendantsByPid[pid] ?? []
                if proc.isRunning && pid > 0 {
                    let combined = Set(previousDescendants).union(descendantPids(of: pid))
                    forceKill(pid: pid, descendants: Array(combined))
                } else if !previousDescendants.isEmpty {
                    forceKillSurvivingDescendants(previousDescendants, expectedParentPid: pid)
                }
            }

            waitUntilAllExit(stillAlive, maxWait: 0.25, pollInterval: 0.01)
        }

        for proc in launched {
            proc.waitUntilExit()
        }
    }

    // MARK: - Private POSIX Helpers

    private static func waitUntilAllExit(
        _ processes: [Process],
        maxWait: TimeInterval,
        pollInterval: TimeInterval
    ) {
        guard maxWait > 0 else { return }
        let deadline = ProcessInfo.processInfo.systemUptime + maxWait
        while processes.contains(where: { $0.isRunning }) {
            let remaining = deadline - ProcessInfo.processInfo.systemUptime
            if remaining <= 0 {
                break
            }
            Thread.sleep(forTimeInterval: min(pollInterval, remaining))
        }
    }

    private static func directChildPids(of parentPid: pid_t) -> [pid_t] {
        guard parentPid > 0 else { return [] }
        let byteCount = proc_listpids(UInt32(PROC_PPID_ONLY), UInt32(parentPid), nil, 0)
        guard byteCount > 0 else { return [] }

        let stride = MemoryLayout<pid_t>.stride
        let capacity = max(Int(byteCount) / stride + 8, 16)
        var pids = [pid_t](repeating: 0, count: capacity)
        let actualBytes = pids.withUnsafeMutableBytes { rawBuffer in
            proc_listpids(
                UInt32(PROC_PPID_ONLY),
                UInt32(parentPid),
                rawBuffer.baseAddress,
                Int32(rawBuffer.count)
            )
        }
        guard actualBytes > 0 else { return [] }

        let count = min(Int(actualBytes) / stride, capacity)
        return pids.prefix(count).filter { $0 > 1 && $0 != parentPid }
    }

    private static func descendantPids(of rootPid: pid_t) -> [pid_t] {
        guard rootPid > 0 else { return [] }
        var visited: Set<pid_t> = [rootPid]
        var result: [pid_t] = []
        var queue: [pid_t] = [rootPid]
        var index = 0
        while index < queue.count {
            let current = queue[index]
            index += 1
            for child in directChildPids(of: current) where visited.insert(child).inserted {
                queue.append(child)
                result.append(child)
            }
        }
        return result.reversed()
    }

    private static func forceKill(pid: pid_t, descendants: [pid_t]) {
        let selfPid = ProcessInfo.processInfo.processIdentifier
        for childPid in descendants where childPid > 1 && childPid != selfPid {
            _ = Darwin.kill(childPid, SIGKILL)
        }
        if pid > 1 && pid != selfPid {
            _ = Darwin.kill(pid, SIGKILL)
        }
    }

    private static func forceKillSurvivingDescendants(
        _ descendants: [pid_t],
        expectedParentPid: pid_t
    ) {
        let selfPid = ProcessInfo.processInfo.processIdentifier
        for childPid in descendants where childPid > 1 && childPid != selfPid {
            guard Darwin.kill(childPid, 0) == 0 else { continue }
            var info = proc_bsdinfo()
            let expectedSize = Int32(MemoryLayout<proc_bsdinfo>.stride)
            let actualSize = proc_pidinfo(
                childPid,
                PROC_PIDTBSDINFO,
                0,
                &info,
                expectedSize
            )
            if actualSize == expectedSize {
                let ppid = pid_t(info.pbi_ppid)
                if ppid == expectedParentPid || ppid == 1 {
                    _ = Darwin.kill(childPid, SIGKILL)
                }
            }
        }
    }
}

private final class DataBox: @unchecked Sendable {
    var data = Data()
}

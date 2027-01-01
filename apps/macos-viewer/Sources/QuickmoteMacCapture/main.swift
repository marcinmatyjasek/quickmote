import Darwin
import Foundation
import QuickmoteMacCaptureCore

// Ignore SIGPIPE so a closed stdout reader exits cleanly with code 0 instead of crashing.
signal(SIGPIPE, SIG_IGN)

let rawArgs = Array(CommandLine.arguments.dropFirst())
let options: MacCaptureCliOptions
do {
    options = try MacCaptureCliOptions.parse(rawArgs)
} catch {
    writeStderrLine(
        QmmcFrameCodec.formatErrorLine(
            code: .invalidConfig,
            detail: "\(error)"
        )
    )
    Darwin.exit(2)
}

if options.showHelp {
    writeStdoutLine(MacCaptureCliOptions.usageText)
    Darwin.exit(0)
}

if options.selfTest {
    do {
        try MacCaptureSelfTest.run()
        writeStdoutLine("SELF_TEST_OK")
        Darwin.exit(0)
    } catch {
        writeStderrLine(
            QmmcFrameCodec.formatErrorLine(
                code: .backendUnavailable,
                detail: "\(error)"
            )
        )
        Darwin.exit(1)
    }
}

let semaphore = DispatchSemaphore(value: 0)
var finalExitCode: Int32 = 1

Task {
    if let query = options.checkApp {
        finalExitCode = runCheckAppJson(query: query)
    } else if let pid = options.terminateAppPid {
        finalExitCode = runTerminateAppPidJson(pid: pid)
    } else if let query = options.findWindow {
        finalExitCode = await runFindWindowJson(
            query: query,
            excludedWindowIds: options.excludeWindowIds
        )
    } else if options.probeJson {
        finalExitCode = await runProbeJson(probeFrames: options.probeFrames)
    } else if options.encode {
        finalExitCode = await runLiveEncodedStreaming(options: options)
    } else {
        finalExitCode = await runLiveStreaming(options: options)
    }
    semaphore.signal()
}

semaphore.wait()
Darwin.exit(finalExitCode)

import AppKit
import Foundation
import QuickmoteViewerCore

private func writeStderr(_ message: String) {
    FileHandle.standardError.write(Data((message + "\n").utf8))
}

let arguments = Array(CommandLine.arguments.dropFirst())

let options: ViewerCliOptions
do {
    options = try ViewerCliOptions.parse(arguments)
} catch {
    writeStderr("Error: \(error)")
    writeStderr("")
    writeStderr(ViewerCliOptions.usageText)
    exit(2)
}

if options.showHelp {
    print(ViewerCliOptions.usageText)
    exit(0)
}

if options.showVersion {
    print("QuickmoteViewer \(ViewerCliOptions.appVersion)")
    exit(0)
}

if options.selfTest {
    let report = SelfTestRunner.run()
    do {
        let json = try SelfTestRunner.encodeReportJSON(report)
        print(json)
    } catch {
        writeStderr("Error encoding self-test report: \(error)")
        exit(1)
    }
    exit(report.status == "PASS" ? 0 : 1)
}

MainActor.assumeIsolated {
    let app = NSApplication.shared
    let delegate = ViewerAppDelegate(options: options)
    app.delegate = delegate
    withExtendedLifetime(delegate) {
        app.run()
    }
}

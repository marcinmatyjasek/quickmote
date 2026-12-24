import AppKit
import Foundation
import QuickmoteAppCore
import QuickmoteViewerCore
import QuickmoteViewerUI

private func writeStderr(_ message: String) {
    FileHandle.standardError.write(Data((message + "\n").utf8))
}

let arguments = Array(CommandLine.arguments.dropFirst())

// When spawned as a viewer subprocess by `quickmote-cli connect --viewer-bin .../Quickmote.app/Contents/MacOS/Quickmote`,
// execute the embedded native viewer under the exact same `io.quickmote.app` bundle identity so macOS
// Accessibility & Input Monitoring TCC permissions granted to Quickmote.app apply directly to CGEventTap.
if AppLaunchMode.isViewerInvocation(arguments) {
    let viewerArgs = AppLaunchMode.viewerArguments(from: arguments)
    let viewerOptions: ViewerCliOptions
    do {
        viewerOptions = try ViewerCliOptions.parse(viewerArgs)
    } catch {
        writeStderr("Error: \(error)")
        writeStderr("")
        writeStderr(ViewerCliOptions.usageText)
        exit(2)
    }

    if viewerOptions.showHelp {
        print(ViewerCliOptions.usageText)
        exit(0)
    }

    if viewerOptions.showVersion {
        print("QuickmoteViewer \(ViewerCliOptions.appVersion)")
        exit(0)
    }

    if viewerOptions.selfTest {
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
        QuickmoteViewerEntry.run(options: viewerOptions)
    }
    exit(0)
}

let options: AppCliOptions
do {
    options = try AppCliOptions.parse(arguments)
} catch {
    writeStderr("Error: \(error.localizedDescription)")
    writeStderr("")
    writeStderr(AppCliOptions.usageText)
    exit(2)
}

if options.showHelp {
    print(AppCliOptions.usageText)
    exit(0)
}

if options.selfTest {
    let result = AppSelfTest.run()
    if result.passed {
        print(result.marker)
        exit(0)
    } else {
        writeStderr("\(result.marker): \(result.error ?? "unknown error")")
        exit(1)
    }
}

MainActor.assumeIsolated {
    let app = NSApplication.shared
    let delegate = QuickmoteAppDelegate(initialLanguage: options.language)
    app.delegate = delegate
    withExtendedLifetime(delegate) {
        app.run()
    }
}
